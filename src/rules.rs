//! Starlark rules: tasks that compute their own command, inputs and outputs.
//!
//! A rule is a Starlark function taking a `ctx` and returning `task(...)`.
//! Rules see the world only through `ctx` (`read`, `read_json`, `read_toml`, `exists`,
//! `glob`, `env`, `which`, `run`, `run_json`), and every call is recorded. The next time the task is
//! needed, the recorded reads are checked and the rule is skipped entirely if
//! none changed. `run`/`run_json` results are kept in the action cache, keyed
//! by command and input hashes, so discovery commands (`cargo metadata`,
//! `go list`) only run when their inputs change.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use starlark::any::ProvidesStaticType;
use starlark::environment::{FrozenModule, Globals, GlobalsBuilder, LibraryExtension, Module};
use starlark::eval::{Evaluator, ReturnFileLoader};
use starlark::starlark_module;
use starlark::syntax::{AstModule, Dialect};
use starlark::values::Value;
use starlark::values::list::UnpackList;

use crate::cache::{ActionResult, Store};
use crate::config::{Batch, Run, TaskConfig};
use crate::files::{self, Globs, Hasher};
use crate::label::Label;
use crate::relpath::RelPath;

const PRELUDE: &str = include_str!("rules/prelude.star");
const PRELUDE_NAME: &str = "@giant//prelude.star";

/// Appended to the rule's module to build `ctx`. (Names starting with `_`
/// are private to a module, hence no underscore prefix.)
const MAKE_CTX: &str = r#"
def giant_make_ctx(name, package, attrs):
    return struct(
        name = name,
        package = package,
        attrs = attrs,
        read = read,
        read_json = read_json,
        read_toml = read_toml,
        exists = exists,
        glob = glob,
        env = env,
        which = which,
        run = run,
        run_json = run_json,
    )
"#;

/// A recorded observation made by a rule, with what was seen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Read {
    File {
        path: String,
        hash: Option<String>,
    },
    Glob {
        include: Vec<String>,
        exclude: Vec<String>,
        hash: String,
    },
    Env {
        name: String,
        hash: Option<String>,
    },
    Run {
        key: String,
        cmd: Vec<String>,
        cwd: String,
        inputs: Vec<String>,
        #[serde(default)]
        env: Vec<String>,
    },
}

/// What a rule returns. Same field names as a TOML task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleTask {
    /// Set on the extra tasks of a rule returning a list: `name = "serde"` on
    /// `//pkg:build` becomes `//pkg:build#serde`.
    pub name: Option<String>,
    pub description: Option<String>,
    pub run: Option<Run>,
    #[serde(default)]
    pub deps: Vec<String>,
    pub inputs: Option<Vec<String>>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    pub depfile: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub dir: Option<String>,
    pub batch: Option<Batch>,
    pub exists: Option<String>,
}

/// Discoverers that `giant init` runs when none are named.
pub const BUILTIN_DISCOVERERS: [&str; 9] =
    ["cargo", "go", "node", "python", "gradle", "cmake", "meson", "docker", "nix"];

/// What a discoverer returns: package path, then task name, then the task
/// as it goes in giant.toml (a command string or a table).
pub type Discovered = BTreeMap<String, BTreeMap<String, serde_json::Value>>;

#[derive(Serialize, Deserialize)]
struct Memo {
    key: String,
    reads: Vec<Read>,
    result: Vec<RuleTask>,
}

pub struct Rules {
    root: PathBuf,
    state_dir: PathBuf,
    store: Arc<Store>,
    hasher: Arc<Hasher>,
}

/// Mutable state reachable from native functions through `Evaluator::extra`.
#[derive(ProvidesStaticType)]
struct Recorder {
    root: PathBuf,
    pkg: RelPath,
    store: Arc<Store>,
    hasher: Arc<Hasher>,
    reads: RefCell<Vec<Read>>,
}

/// A Starlark error as text. `fail()` messages and errors from giant's
/// primitives are written for people, so they come without the traceback;
/// everything else keeps its location.
fn star_err(e: starlark::Error) -> anyhow::Error {
    match e.kind() {
        starlark::ErrorKind::Fail(msg) | starlark::ErrorKind::Native(msg) => anyhow!("{}", format!("{msg:#}").trim()),
        _ => anyhow!("{e}"),
    }
}

fn recorder<'a>(eval: &'a Evaluator) -> anyhow::Result<&'a Recorder> {
    eval.extra.and_then(|e| e.downcast_ref::<Recorder>()).context("rule primitives are only available inside a rule")
}

impl Recorder {
    /// A path as rules write it (package-relative, `//` workspace-relative,
    /// or absolute inside the workspace) to workspace-relative.
    fn ws_path(&self, p: &str) -> Result<String> {
        if !p.starts_with("//") && Path::new(p).is_absolute() {
            return Ok(RelPath::under(&self.root, Path::new(p))?.into());
        }
        files::to_workspace_pattern(p, &self.pkg)
    }

    /// Workspace-relative back to how a rule writes paths: package-relative
    /// inside the package, `//`-prefixed outside it.
    fn rule_path(&self, ws_rel: &str) -> String {
        if self.pkg.is_root() {
            return ws_rel.to_string();
        }
        match ws_rel.strip_prefix(self.pkg.as_str()).and_then(|rest| rest.strip_prefix('/')) {
            Some(rest) => rest.to_string(),
            None => format!("//{ws_rel}"),
        }
    }

    fn ws_paths(&self, paths: &[String]) -> Result<Vec<String>> {
        paths.iter().map(|p| self.ws_path(p)).collect()
    }

    fn record(&self, r: Read) {
        self.reads.borrow_mut().push(r);
    }

    /// Record a file observation and return its workspace-relative path.
    fn observe_file(&self, path: &str) -> Result<String> {
        let rel = self.ws_path(path)?;
        let hash = self.hasher.hash(&rel).ok();
        self.record(Read::File { path: rel.clone(), hash });
        Ok(rel)
    }

    /// `dir` is where it runs, the package when empty.
    fn run(&self, cmd: &[String], inputs: &[String], env: &[String], dir: &str) -> Result<Vec<u8>> {
        let (prog, args) = cmd.split_first().context("run: empty command")?;
        let inputs = self.ws_paths(inputs)?;
        let cwd = if dir.is_empty() { self.pkg.to_string() } else { self.ws_path(dir)? };
        let key = run_key(&self.root, &self.hasher, cmd, &cwd, &inputs, env)?;
        let env = env.to_vec();
        self.record(Read::Run { key: key.clone(), cmd: cmd.to_vec(), cwd: cwd.clone(), inputs, env });
        if let Some(stdout) =
            self.store.get_action(&key).and_then(|r| r.log).and_then(|h| self.store.read_blob(&h).ok())
        {
            return Ok(stdout);
        }
        let out = Command::new(prog)
            .args(args)
            .current_dir(self.root.join(&cwd))
            .output()
            .with_context(|| format!("running `{}`", cmd.join(" ")))?;
        if !out.status.success() {
            bail!("`{}` failed: {}", cmd.join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        let log = Some(self.store.put_bytes(&out.stdout)?);
        self.store.put_action(&key, &ActionResult { outputs: Vec::new(), log, duration_ms: 0 })?;
        Ok(out.stdout)
    }
}

/// `env` names variables whose values count, beyond PATH.
fn run_key(
    root: &Path,
    hasher: &Hasher,
    cmd: &[String],
    cwd: &str,
    inputs: &[String],
    env: &[String],
) -> Result<String> {
    let files = files::hash_all(hasher, &Globs::new(inputs, &[])?.walk(root, true)?)?;
    let mut h = blake3::Hasher::new();
    h.update(b"giant-rule-run-v2");
    // Outputs like `cargo metadata`'s hold absolute paths, and PATH picks the tool.
    let env: Vec<_> =
        std::iter::once("PATH").chain(env.iter().map(String::as_str)).map(|n| (n, std::env::var(n).ok())).collect();
    h.update(&serde_json::to_vec(&(root, env, cmd, cwd, files))?);
    Ok(h.finalize().to_hex().to_string())
}

fn glob_hash(list: &[RelPath]) -> String {
    files::hash_bytes(list.join("\n").as_bytes())
}

fn env_hash(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| files::hash_bytes(v.as_bytes()))
}

/// Parse JSON, or a stream of concatenated JSON values (as `go list -json`
/// prints) into a list.
fn parse_json(bytes: &[u8]) -> Result<serde_json::Value> {
    if let Ok(v) = serde_json::from_slice(bytes) {
        return Ok(v);
    }
    let values = serde_json::Deserializer::from_slice(bytes)
        .into_iter::<serde_json::Value>()
        .collect::<Result<Vec<_>, _>>()
        .context("command output is not JSON")?;
    Ok(serde_json::Value::Array(values))
}

fn read_file(eval: &Evaluator, path: &str) -> anyhow::Result<String> {
    let r = recorder(eval)?;
    let rel = r.observe_file(path)?;
    std::fs::read_to_string(r.root.join(&rel)).with_context(|| format!("read: {path}"))
}

#[starlark_module]
fn primitives(builder: &mut GlobalsBuilder) {
    /// Contents of a file, relative to the package (`//` for the workspace root).
    fn read(path: &str, eval: &mut Evaluator) -> anyhow::Result<String> {
        read_file(eval, path)
    }

    /// A JSON file, parsed, relative to the package. A leading byte order mark
    /// is skipped, as Node does.
    fn read_json<'v>(path: &str, eval: &mut Evaluator<'v, '_, '_>) -> anyhow::Result<Value<'v>> {
        let text = read_file(eval, path)?;
        let value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .with_context(|| format!("{path} isn't valid JSON"))?;
        Ok(eval.heap().alloc(value))
    }

    /// A TOML file, parsed, relative to the package.
    fn read_toml<'v>(path: &str, eval: &mut Evaluator<'v, '_, '_>) -> anyhow::Result<Value<'v>> {
        let value: serde_json::Value =
            toml::from_str(&read_file(eval, path)?).with_context(|| format!("{path} isn't valid TOML"))?;
        Ok(eval.heap().alloc(value))
    }

    /// Whether an absolute path is inside the workspace.
    fn inside(path: &str, eval: &mut Evaluator) -> anyhow::Result<bool> {
        Ok(recorder(eval)?.ws_path(path).is_ok())
    }

    /// An absolute path inside the workspace, as a package-relative (or `//`) path.
    fn relpath(path: &str, eval: &mut Evaluator) -> anyhow::Result<String> {
        let r = recorder(eval)?;
        Ok(r.rule_path(&r.ws_path(path)?))
    }

    fn exists(path: &str, eval: &mut Evaluator) -> anyhow::Result<bool> {
        let r = recorder(eval)?;
        let rel = r.observe_file(path)?;
        Ok(r.root.join(rel).exists())
    }

    /// Files matching the patterns, as paths relative to the package.
    fn glob(
        include: UnpackList<String>,
        #[starlark(require = named, default = UnpackList::default())] exclude: UnpackList<String>,
        eval: &mut Evaluator,
    ) -> anyhow::Result<Vec<String>> {
        let r = recorder(eval)?;
        let inc = r.ws_paths(&include.items)?;
        let exc = r.ws_paths(&exclude.items)?;
        let list = Globs::new(&inc, &exc)?.walk(&r.root, true)?;
        r.record(Read::Glob { include: inc, exclude: exc, hash: glob_hash(&list) });
        Ok(list.iter().map(|p| r.rule_path(p)).collect())
    }

    fn env(name: &str, #[starlark(default = "")] default: &str, eval: &mut Evaluator) -> anyhow::Result<String> {
        let r = recorder(eval)?;
        r.record(Read::Env { name: name.to_string(), hash: env_hash(name) });
        Ok(std::env::var(name).unwrap_or_else(|_| default.to_string()))
    }

    /// Whether a program is on `PATH`.
    fn which(name: &str, eval: &mut Evaluator) -> anyhow::Result<bool> {
        let r = recorder(eval)?;
        r.record(Read::Env { name: "PATH".into(), hash: env_hash("PATH") });
        Ok(files::on_path(name))
    }

    /// Run a command in `dir` (the package directory by default) and return its
    /// stdout. Cached on the command, `dir`, the hashes of `inputs`, PATH and the
    /// variables in `env`.
    fn run(
        cmd: UnpackList<String>,
        #[starlark(require = named, default = UnpackList::default())] inputs: UnpackList<String>,
        #[starlark(require = named, default = UnpackList::default())] env: UnpackList<String>,
        #[starlark(require = named, default = "")] dir: &str,
        eval: &mut Evaluator,
    ) -> anyhow::Result<String> {
        let out = recorder(eval)?.run(&cmd.items, &inputs.items, &env.items, dir)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Like `run`, parsing stdout as JSON (or a stream of JSON values).
    fn run_json<'v>(
        cmd: UnpackList<String>,
        #[starlark(require = named, default = UnpackList::default())] inputs: UnpackList<String>,
        #[starlark(require = named, default = UnpackList::default())] env: UnpackList<String>,
        #[starlark(require = named, default = "")] dir: &str,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<Value<'v>> {
        let out = recorder(eval)?.run(&cmd.items, &inputs.items, &env.items, dir)?;
        Ok(eval.heap().alloc(parse_json(&out)?))
    }

    /// The value a rule returns: the same fields as a task in giant.toml.
    fn task<'v>(#[starlark(kwargs)] kwargs: Value<'v>) -> anyhow::Result<Value<'v>> {
        Ok(kwargs)
    }
}

fn globals() -> Globals {
    GlobalsBuilder::extended_by(&[
        LibraryExtension::StructType,
        LibraryExtension::Json,
        LibraryExtension::Map,
        LibraryExtension::Filter,
        LibraryExtension::Print,
    ])
    .with(primitives)
    .build()
}

/// Rule source files with everything they `load`: (module id, source) in
/// load order; the entry file is last.
type Sources = Vec<(String, String)>;

impl Rules {
    pub fn new(root: PathBuf, state_dir: PathBuf, store: Arc<Store>, hasher: Arc<Hasher>) -> Rules {
        Rules { root, state_dir, store, hasher }
    }

    /// Where a rule reference points: (module id, function name). Bare names
    /// are built-in rules; `path.star:name` is a file relative to the package,
    /// or the workspace root with `//`.
    fn locate(&self, rule: &str, pkg: &RelPath) -> Result<(String, String)> {
        match rule.rsplit_once(':') {
            None => Ok((PRELUDE_NAME.to_string(), rule.to_string())),
            Some((file, name)) => {
                if !file.ends_with(".star") {
                    bail!("rule `{rule}`: expected `path/to/file.star:function`");
                }
                Ok((format!("//{}", files::to_workspace_pattern(file, pkg)?), name.to_string()))
            }
        }
    }

    fn source(&self, id: &str) -> Result<String> {
        if id == PRELUDE_NAME {
            return Ok(PRELUDE.to_string());
        }
        let rel = id.strip_prefix("//").unwrap_or(id);
        std::fs::read_to_string(self.root.join(rel)).with_context(|| format!("reading rule file {id}"))
    }

    fn collect_sources(&self, id: &str, out: &mut Sources, stack: &mut Vec<String>) -> Result<()> {
        if out.iter().any(|(f, _)| f == id) {
            return Ok(());
        }
        if stack.iter().any(|s| s == id) {
            bail!("load cycle: {} -> {id}", stack.join(" -> "));
        }
        let src = self.source(id)?;
        let ast = AstModule::parse(id, src.clone(), &Dialect::Extended).map_err(star_err)?;
        stack.push(id.to_string());
        for load in ast.loads() {
            self.collect_sources(&resolve_load(id, load.module_id)?, out, stack)?;
        }
        stack.pop();
        out.push((id.to_string(), src));
        Ok(())
    }

    /// The tasks a rule task expands to, as (name, config): the task itself
    /// first, then any extra `name#sub` tasks the rule returned.
    pub fn expand(&self, label: &Label, cfg: &TaskConfig) -> Result<Vec<(String, TaskConfig)>> {
        let rule = cfg.rule.as_deref().expect("expand is only called for rule tasks");
        let (module_id, func) = self.locate(rule, &label.pkg)?;
        let mut sources = Sources::default();
        self.collect_sources(&module_id, &mut sources, &mut Vec::new())?;
        let attrs = serde_json::to_value(&cfg.attrs)?;
        let sources_hash = files::hash_bytes(&serde_json::to_vec(&sources)?);
        let key = files::hash_bytes(&serde_json::to_vec(&(sources_hash, &func, label, &attrs))?);

        let memo_path = self.memo_path(label);
        let memo: Option<Memo> = std::fs::read(&memo_path).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let result = match memo.filter(|m| m.key == key && self.still_valid(&m.reads)) {
            Some(m) => m.result,
            None => {
                let (value, reads) = self
                    .call(&sources, &func, &label.name, &label.pkg, attrs)
                    .with_context(|| format!("evaluating rule `{rule}` for {label}"))?;
                let value = if value.is_array() { value } else { serde_json::Value::Array(vec![value]) };
                let result = serde_json::from_value(value).with_context(|| format!("rule `{rule}` result"))?;
                let memo = Memo { key, reads, result };
                files::write_atomic(&memo_path, &serde_json::to_vec_pretty(&memo)?)?;
                memo.result
            }
        };
        split(label, cfg, result).with_context(|| format!("rule `{rule}` for {label}"))
    }

    /// The description the rule gave last time it ran for `label`, without
    /// checking it's still current: one small file read, cheap enough for listing.
    pub fn last_description(&self, label: &Label) -> Option<String> {
        let memo: Memo = serde_json::from_slice(&std::fs::read(self.memo_path(label)).ok()?).ok()?;
        memo.result.into_iter().find(|t| t.name.is_none())?.description
    }

    fn memo_path(&self, label: &Label) -> PathBuf {
        files::label_file(&self.state_dir.join("rules"), label)
    }

    fn still_valid(&self, reads: &[Read]) -> bool {
        reads.iter().all(|r| match r {
            Read::File { path, hash } => self.hasher.hash(path).ok() == *hash,
            Read::Glob { include, exclude, hash } => Globs::new(include, exclude)
                .and_then(|g| g.walk(&self.root, true))
                .is_ok_and(|list| glob_hash(&list) == *hash),
            Read::Env { name, hash } => env_hash(name) == *hash,
            Read::Run { key, cmd, cwd, inputs, env } => {
                run_key(&self.root, &self.hasher, cmd, cwd, inputs, env).is_ok_and(|k| k == *key)
            }
        })
    }

    /// Run a discoverer: a built-in name (see [`BUILTIN_DISCOVERERS`]) or
    /// `path.star:function`, relative to the workspace root. It returns the
    /// tasks it found, by package: `{"cmd/api": {"api": {...}}}`.
    pub fn discover(&self, reference: &str) -> Result<Discovered> {
        let (module_id, func) = match reference.split_once(':') {
            None => (PRELUDE_NAME.to_string(), format!("discover_{reference}")),
            Some(_) => self.locate(reference, &RelPath::default())?,
        };
        let mut sources = Sources::default();
        self.collect_sources(&module_id, &mut sources, &mut Vec::new())?;
        let (value, _) = self
            .call(&sources, &func, reference, &RelPath::default(), serde_json::json!({}))
            .with_context(|| format!("running discoverer `{reference}`"))?;
        serde_json::from_value(value)
            .with_context(|| format!("discoverer `{reference}` must return {{package: {{task: entry}}}}"))
    }

    /// Call `func` in the last of `sources` with a fresh `ctx`.
    fn call(
        &self,
        sources: &Sources,
        func: &str,
        name: &str,
        pkg: &RelPath,
        attrs: serde_json::Value,
    ) -> Result<(serde_json::Value, Vec<Read>)> {
        let globals = globals();
        let rec = Recorder {
            root: self.root.clone(),
            pkg: pkg.clone(),
            store: self.store.clone(),
            hasher: self.hasher.clone(),
            reads: RefCell::new(Vec::new()),
        };
        // Dependencies first, frozen so later modules can load them.
        let mut frozen: BTreeMap<String, FrozenModule> = BTreeMap::new();
        let ((id, src), deps) = sources.split_last().context("no rule sources")?;
        for (id, src) in deps {
            let m = eval_module(id, src, &globals, &frozen, &rec, None)?;
            frozen.insert(id.clone(), m.context("module frozen")?);
        }
        let mut out: Option<Result<serde_json::Value>> = None;
        eval_module(
            id,
            src,
            &globals,
            &frozen,
            &rec,
            Some(&mut |module, eval| {
                out = Some((|| {
                    let rule = module.get(func).with_context(|| format!("no function `{func}` in {id}"))?;
                    eval.eval_module(
                        AstModule::parse("<ctx>", MAKE_CTX.into(), &Dialect::Extended).map_err(star_err)?,
                        &globals,
                    )
                    .map_err(star_err)?;
                    let make = module.get("giant_make_ctx").context("ctx helper")?;
                    let heap = module.heap();
                    let ctx = eval
                        .eval_function(
                            make,
                            &[heap.alloc(name), heap.alloc(pkg.as_str()), heap.alloc(attrs.clone())],
                            &[],
                        )
                        .map_err(star_err)?;
                    eval.eval_function(rule, &[ctx], &[]).map_err(star_err)?.to_json_value()
                })());
            }),
        )?;
        let value = out.context("rule did not run")??;
        Ok((value, rec.reads.into_inner()))
    }
}

type Then<'f> = &'f mut dyn for<'v> FnMut(&Module<'v>, &mut Evaluator<'v, '_, '_>);

/// Evaluate one module. With `then`, call it with the live module instead of
/// freezing.
fn eval_module(
    id: &str,
    src: &str,
    globals: &Globals,
    frozen: &BTreeMap<String, FrozenModule>,
    rec: &Recorder,
    then: Option<Then<'_>>,
) -> Result<Option<FrozenModule>> {
    let ast = AstModule::parse(id, src.to_string(), &Dialect::Extended).map_err(star_err)?;
    let loads: Vec<(String, String)> = ast
        .loads()
        .iter()
        .map(|l| Ok((l.module_id.to_string(), resolve_load(id, l.module_id)?)))
        .collect::<Result<_>>()?;
    let modules = loads.iter().map(|(written, resolved)| (written.as_str(), &frozen[resolved])).collect();
    let loader = ReturnFileLoader { modules: &modules };
    Module::with_temp_heap(|module| {
        {
            let mut eval = Evaluator::new(&module);
            eval.extra = Some(rec);
            eval.set_loader(&loader);
            eval.eval_module(ast, globals).map_err(star_err)?;
            if let Some(then) = then {
                then(&module, &mut eval);
                return Ok(None);
            }
        }
        Ok(Some(module.freeze().map_err(|e| anyhow!("{e:?}"))?))
    })
}

/// `load("//rules/x.star", ...)` is workspace-relative; anything else is
/// relative to the loading file.
fn resolve_load(from: &str, target: &str) -> Result<String> {
    if target.starts_with("//") || target.starts_with('@') {
        return Ok(target.to_string());
    }
    let dir = from.strip_prefix("//").and_then(|f| f.rsplit_once('/')).map_or("", |(d, _)| d);
    Ok(format!("//{}", RelPath::default().join(dir)?.join(target)?))
}

/// Turn a rule's tasks into configs. The unnamed one is the task itself,
/// merged with its TOML; without one, the task depends on all the others.
/// Extra tasks get the TOML's env, dir and shell. `#sub` in deps names a
/// sibling.
fn split(label: &Label, cfg: &TaskConfig, tasks: Vec<RuleTask>) -> Result<Vec<(String, TaskConfig)>> {
    let entry = &label.name;
    let (mut main, subs): (Vec<_>, Vec<_>) = tasks.into_iter().partition(|t| t.name.is_none());
    if main.len() > 1 {
        bail!("returned {} tasks without a `name`; at most one is allowed", main.len());
    }
    let main = main.pop().unwrap_or_else(|| RuleTask {
        deps: subs.iter().flat_map(|t| &t.name).map(|n| format!("#{n}")).collect(),
        ..Default::default()
    });
    let base = TaskConfig {
        env: cfg.env.clone(),
        dir: cfg.dir.clone(),
        shell: cfg.shell.clone(),
        cache: cfg.cache,
        ..Default::default()
    };
    let mut out = vec![(entry.clone(), merge(cfg, main))];
    for t in subs {
        let name = t.name.as_deref().unwrap_or_default();
        if name.is_empty() || name.contains(['#', '/', ':']) || name.contains(char::is_whitespace) {
            bail!("invalid task name `{name}`");
        }
        let full = format!("{entry}#{name}");
        out.push((full, merge(&base, t)));
    }
    for d in out.iter_mut().flat_map(|(_, t)| &mut t.deps) {
        if d.starts_with('#') {
            *d = format!("{entry}{d}");
        }
    }
    Ok(out)
}

/// Fields set in giant.toml win over the rule's; deps, env and tools are combined.
fn merge(cfg: &TaskConfig, rule: RuleTask) -> TaskConfig {
    let mut out = cfg.clone();
    out.description = out.description.or(rule.description);
    out.run = out.run.or(rule.run);
    out.inputs = out.inputs.or(rule.inputs);
    if out.outputs.is_empty() {
        out.outputs = rule.outputs;
    }
    out.depfile = out.depfile.or(rule.depfile);
    out.batch = out.batch.or(rule.batch);
    out.exists = out.exists.or(rule.exists);
    out.dir = out.dir.or(rule.dir);
    out.deps = rule.deps.into_iter().chain(out.deps).collect();
    out.env = rule.env.into_iter().chain(out.env).collect();
    out.tools = rule.tools.into_iter().chain(out.tools).collect();
    out.rule = None;
    out.attrs.clear();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Step;
    use std::fs;

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        rules: Rules,
    }

    fn fixture(files: &[(&str, &str)]) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        for (rel, text) in files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        let store = Arc::new(Store::open(root.join(".cache"), None, false));
        let hasher = Arc::new(Hasher::load(&root, &root.join(".giant")));
        let rules = Rules::new(root.clone(), root.join(".giant"), store, hasher);
        Fixture { _tmp: tmp, root, rules }
    }

    fn task(rule: &str, attrs: &[(&str, &str)]) -> TaskConfig {
        TaskConfig {
            rule: Some(rule.into()),
            attrs: attrs.iter().map(|(k, v)| (k.to_string(), toml::Value::String(v.to_string()))).collect(),
            ..Default::default()
        }
    }

    const RULE: &str = r#"
load("helpers.star", "prefix")

def copy(ctx):
    srcs = ctx.glob(["src/*.txt"])
    count = ctx.run(["sh", "-c", "echo run >> ../runs.log; ls src | wc -l"], inputs = ["src/*.txt"]).strip()
    return task(
        run = prefix + " " + " ".join(srcs) + " > " + ctx.attrs["out"],
        inputs = srcs,
        outputs = [ctx.attrs["out"]],
        description = "copies " + count + " files",
    )
"#;

    #[test]
    fn evaluates_user_rule_with_loads() {
        let f = fixture(&[
            ("rules/copy.star", RULE),
            ("rules/helpers.star", "prefix = 'cat'\n"),
            ("pkg/src/a.txt", "a"),
            ("pkg/src/b.txt", "b"),
        ]);
        let label = Label::new("pkg".into(), "copy");
        let t = f.rules.expand(&label, &task("//rules/copy.star:copy", &[("out", "all.txt")])).unwrap().remove(0).1;
        assert_eq!(t.run.unwrap().steps(), [Step::Shell("cat src/a.txt src/b.txt > all.txt".into())]);
        assert_eq!(t.inputs.unwrap(), ["src/a.txt", "src/b.txt"]);
        assert_eq!(t.outputs, ["all.txt"]);
        assert_eq!(t.description.as_deref(), Some("copies 2 files"));
        assert!(t.rule.is_none());
    }

    #[test]
    fn rules_read_toml() {
        let rule = "def r(ctx):\n    p = ctx.read_toml(\"pyproject.toml\")\n    return task(run = \" \".join(p[\"project\"][\"dependencies\"]))\n";
        let f = fixture(&[
            ("rules/r.star", rule),
            ("pkg/pyproject.toml", "[project]\nname = \"a\"\ndependencies = [\"httpx\", \"rich\"]\n"),
            ("bad/pyproject.toml", "[project\n"),
        ]);
        let t = f.rules.expand(&Label::new("pkg".into(), "r"), &task("//rules/r.star:r", &[])).unwrap().remove(0).1;
        assert_eq!(t.run.unwrap().steps(), [Step::Shell("httpx rich".into())]);
        let err = f.rules.expand(&Label::new("bad".into(), "r"), &task("//rules/r.star:r", &[])).unwrap_err();
        assert!(format!("{err:#}").contains("pyproject.toml isn't valid TOML"), "{err:#}");
    }

    #[test]
    fn memoized_until_a_read_changes() {
        let f =
            fixture(&[("rules/copy.star", RULE), ("rules/helpers.star", "prefix = 'cat'\n"), ("pkg/src/a.txt", "a")]);
        let label = Label::new("pkg".into(), "copy");
        let cfg = task("//rules/copy.star:copy", &[("out", "all.txt")]);
        let runs = || fs::read_to_string(f.root.join("runs.log")).unwrap().lines().count();
        f.rules.expand(&label, &cfg).unwrap();
        f.rules.expand(&label, &cfg).unwrap();
        assert_eq!(runs(), 1, "second expansion reuses the memo");

        fs::write(f.root.join("pkg/src/b.txt"), "b").unwrap();
        let t = f.rules.expand(&label, &cfg).unwrap().remove(0).1;
        assert_eq!(t.inputs.unwrap().len(), 2);
        assert_eq!(runs(), 2, "glob changed: rule and its command rerun");

        // Rule source changes invalidate too.
        fs::write(f.root.join("rules/helpers.star"), "prefix = 'cat -n'\n").unwrap();
        let t = f.rules.expand(&label, &cfg).unwrap().remove(0).1;
        assert!(t.run.unwrap().steps()[0].to_string().starts_with("cat -n"));
        assert_eq!(runs(), 2, "same command and inputs: cached run");
    }

    #[test]
    fn toml_fields_win() {
        let f = fixture(&[("rules/copy.star", RULE), ("rules/helpers.star", "prefix = 'cat'\n")]);
        let mut cfg = task("//rules/copy.star:copy", &[("out", "o")]);
        cfg.run = Some(Run::Script("custom".into()));
        cfg.deps = vec!["x".into()];
        let t = f.rules.expand(&Label::new("".into(), "c"), &cfg).unwrap().remove(0).1;
        assert_eq!(t.run.unwrap().steps(), [Step::Shell("custom".into())]);
        assert_eq!(t.deps, ["x"]);
    }

    #[test]
    fn errors_name_the_rule() {
        let f = fixture(&[("r.star", "def bad(ctx):\n    return task(nope = 1)\n")]);
        let err = f.rules.expand(&Label::new("".into(), "t"), &task("//r.star:bad", &[])).unwrap_err();
        assert!(format!("{err:#}").contains("nope"), "{err:#}");
        let err = f.rules.expand(&Label::new("".into(), "t"), &task("//r.star:missing", &[])).unwrap_err();
        assert!(format!("{err:#}").contains("no function `missing`"), "{err:#}");
    }

    #[test]
    fn json_streams() {
        assert_eq!(parse_json(b"{\"a\":1}\n{\"a\":2}").unwrap(), serde_json::json!([{"a": 1}, {"a": 2}]));
        assert_eq!(parse_json(b"[1]").unwrap(), serde_json::json!([1]));
        assert!(parse_json(b"nope").is_err());
    }

    #[test]
    fn load_paths() {
        assert_eq!(resolve_load("//rules/a.star", "b.star").unwrap(), "//rules/b.star");
        assert_eq!(resolve_load("//rules/a.star", "//x/c.star").unwrap(), "//x/c.star");
        assert_eq!(resolve_load("//a.star", "lib/b.star").unwrap(), "//lib/b.star");
    }
}
