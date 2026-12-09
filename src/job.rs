//! A task ready to execute, and how its cache key is computed and explained.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::args;
use crate::config::{Cpus, Step};
use crate::files::{self, Globs, Hasher};
use crate::label::Label;
use crate::plan::Node;
use crate::relpath::RelPath;
use crate::workspace::Workspace;

const KEY_VERSION: &str = "giant-action-v1";

/// Everything needed to run one task, detached from the workspace so it can
/// move to a worker thread.
#[derive(Debug, Clone)]
pub struct Job {
    pub label: Label,
    pub steps: Vec<Step>,
    pub shell: Vec<String>,
    pub args: Vec<String>,
    pub root: PathBuf,
    /// Working directory, relative to the workspace root.
    pub cwd: RelPath,
    /// Environment set by config (workspace, package, task), plus GIANT_* vars.
    pub env: BTreeMap<String, String>,
    pub cache: Option<CacheSpec>,
    /// Set on the process but not part of the key: the compiler cache wiring.
    pub tool_env: BTreeMap<String, String>,
    /// The `confirm` question, arguments filled in.
    pub confirm: Option<String>,
    pub interactive: bool,
    /// Slots it takes from `-j`; `usize::MAX` for all of them.
    pub cpus: usize,
    pub batch: Option<BatchSpec>,
}

/// How a task joins a batch, arguments filled in.
#[derive(Debug, Clone)]
pub struct BatchSpec {
    /// Tasks batch when their keys match: same group, base command, directory
    /// and environment.
    pub key: String,
    pub run: Vec<String>,
    pub each: Vec<String>,
    pub after: Vec<String>,
    pub id: Option<String>,
    pub failed: Option<FailedSpec>,
}

/// `batch.failed`, its patterns compiled.
#[derive(Debug, Clone)]
pub struct FailedSpec {
    pub pattern: regex::Regex,
    pub exit: Vec<i32>,
    pub stopped: Option<regex::Regex>,
}

#[derive(Debug, Clone, Default)]
pub struct CacheSpec {
    /// Workspace-relative include globs.
    pub inputs: Vec<String>,
    /// Workspace-relative exclude globs (`!` entries and the task's own outputs).
    pub excludes: Vec<String>,
    /// Environment variable names whose values are inputs.
    pub env_inputs: Vec<String>,
    /// Programs the task runs, as `tools` lists them.
    pub tools: Vec<String>,
    /// Workspace-relative output patterns.
    pub outputs: Vec<String>,
    /// Workspace-relative dep file path.
    pub depfile: Option<String>,
    /// `[workspace] inputs` files. Kept apart because a dep file never narrows them.
    pub workspace: Vec<String>,
    /// Run on a miss; success means the result exists elsewhere.
    pub exists: Option<Step>,
}

impl Job {
    pub fn from_node(ws: &Workspace, node: &Node) -> Result<Job> {
        let t = &node.task;
        let pkg = ws.package(&node.label.pkg)?.context("package vanished")?;
        let params = args::parse_spec(&t.args).with_context(|| format!("in {}", node.label))?;
        // Positional parameters: the bound values in order, or the raw words
        // when the task declares no `args`.
        let (bound, positional) = if params.is_empty() {
            (Vec::new(), node.args.clone())
        } else {
            let bound = args::bind(&params, &node.args)?;
            let positional = bound.iter().flat_map(|(_, v)| v.clone()).collect();
            (bound, positional)
        };
        args::check_choices(&bound, &t.choices).with_context(|| format!("in {}", node.label))?;
        let cwd = match &t.dir {
            Some(d) => node.label.pkg.resolve(d)?,
            None => node.label.pkg.clone(),
        };
        let root_s = ws.root.to_string_lossy().to_string();
        let pkg_dir_s = pkg.dir.to_string_lossy().to_string();
        let raw = [("root", root_s.clone()), ("dir", pkg_dir_s.clone())];
        let confirm = t.confirm.as_deref().map(|q| args::substitute(q, &bound, &raw, false)).transpose()?;
        let mut steps = t
            .run
            .as_ref()
            .map(|r| r.steps().iter().map(|s| args::substitute_step(s, &bound, &raw)).collect::<Result<Vec<_>>>())
            .transpose()
            .with_context(|| format!("in {}", node.label))?
            .unwrap_or_default();
        // `test = "cargo test"` with `giant test my_test` should run
        // `cargo test my_test`: extra words go on the end of the last command,
        // unless the script already uses positional parameters.
        let uses_positional = |s: &Step| matches!(s, Step::Shell(s) if args::uses_positional(s));
        let extra_words = params.is_empty() && !node.args.is_empty();
        if extra_words && !steps.iter().any(uses_positional) {
            match steps.last_mut() {
                Some(Step::Shell(last)) => {
                    last.push(' ');
                    last.push_str(&shell_words::join(&node.args));
                }
                Some(Step::Argv(last)) => last.extend(node.args.iter().cloned()),
                None => {
                    let hint = if node.args.iter().any(|a| a.starts_with('-')) {
                        "; giant's own flags go before the task name"
                    } else {
                        ""
                    };
                    bail!("`{}` has no command to pass `{}` to{hint}", node.label, shell_words::join(&node.args));
                }
            }
        }

        let builtin = [
            ("GIANT_ROOT", root_s),
            ("GIANT_PACKAGE", node.label.pkg.to_string()),
            ("GIANT_PACKAGE_DIR", pkg_dir_s),
            ("GIANT_TASK", node.label.to_string()),
        ];
        let mut env: BTreeMap<String, String> = builtin.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        // Layers apply root, package, task; each value can refer to the GIANT_*
        // variables, earlier entries and the process environment.
        for layer in [&ws.root_package().env, &pkg.env, &t.env] {
            for (k, v) in layer {
                let value = args::expand_env(v, |n| env.get(n).cloned().or_else(|| std::env::var(n).ok()));
                env.insert(k.clone(), value);
            }
        }
        env.extend(builtin.map(|(k, v)| (k.to_string(), v)));

        let cache = match t.inputs.as_ref().filter(|_| t.cached()) {
            None => None,
            Some(inputs) => {
                let p = &node.label.pkg;
                // `outputs = ["target/{{profile}}/app"]`: arguments work in paths too.
                let sub = |list: &[String]| args::substitute_list(list, &bound, &[]);
                let (inputs, excludes, env_inputs) = split_inputs(&sub(inputs)?, p)?;
                let (workspace, _, ws_env) = split_inputs(&ws.settings.inputs, &RelPath::default())?;
                let mut spec = CacheSpec {
                    inputs,
                    excludes,
                    env_inputs: env_inputs.into_iter().chain(ws_env).collect(),
                    tools: t.tools.clone(),
                    depfile: t.depfile.as_deref().map(|d| files::to_workspace_pattern(d, &cwd)).transpose()?,
                    workspace,
                    exists: t
                        .exists
                        .as_ref()
                        .map(|e| args::substitute_step(&Step::Shell(e.clone()), &bound, &raw))
                        .transpose()?,
                    ..Default::default()
                };
                for o in sub(&t.outputs)? {
                    let o = files::to_workspace_pattern(&o, p)?;
                    spec.excludes.push(o.clone());
                    spec.outputs.push(o);
                }
                spec.excludes.extend(spec.depfile.clone());
                Some(spec)
            }
        };

        // Extra words only go on the task's own command, so such a run doesn't batch.
        let batch = match &t.batch {
            Some(b) if cache.is_some() && !t.interactive && !extra_words => {
                let run = args::substitute_list(&b.run, &bound, &raw)?;
                let each = args::substitute_list(&b.each, &bound, &raw)?;
                let after = args::substitute_list(&b.after, &bound, &raw)?;
                let shared: BTreeMap<_, _> = env
                    .iter()
                    .filter(|(k, _)| !matches!(k.as_str(), "GIANT_PACKAGE" | "GIANT_PACKAGE_DIR" | "GIANT_TASK"))
                    .collect();
                let key = serde_json::to_string(&(&b.group, &run, &after, &b.failed, &cwd, shared))?;
                let failed = match &b.failed {
                    Some(_) if b.id.is_none() => bail!("in {}: `batch.failed` needs an `id` for the task", node.label),
                    Some(f) => {
                        let regex = |s: &str| {
                            regex::Regex::new(s).with_context(|| format!("in {}: `batch.failed` pattern", node.label))
                        };
                        let pattern = regex(&f.pattern)?;
                        if pattern.captures_len() < 2 {
                            bail!("in {}: the `batch.failed` pattern needs a group capturing the `id`", node.label);
                        }
                        let stopped = f.stopped.as_deref().map(regex).transpose()?;
                        Some(FailedSpec { pattern, exit: f.exit.clone(), stopped })
                    }
                    None => None,
                };
                Some(BatchSpec { key, run, each, after, id: b.id.clone(), failed })
            }
            _ => None,
        };

        Ok(Job {
            label: node.label.clone(),
            steps,
            shell: t.shell.clone().unwrap_or_else(|| ws.shell()),
            args: positional,
            root: ws.root.clone(),
            cwd,
            env,
            tool_env: ws.compiler_env(),
            cache,
            interactive: t.interactive,
            confirm,
            cpus: match t.cpus {
                None => 1,
                Some(Cpus::Count(n)) => n,
                Some(Cpus::All) => usize::MAX,
            },
            batch,
        })
    }

    /// Compute the key parts for this job given its deps' output digests.
    pub fn key_parts(&self, hasher: &Hasher, deps: BTreeMap<String, String>) -> Result<KeyParts> {
        let spec = self.cache.as_ref().context("task is not cacheable")?;
        let globs = Globs::new(&spec.inputs, &spec.excludes)?;
        let list = globs.walk(&self.root, true)?;
        let files = files::hash_all(hasher, &list)?;
        let workspace = files::hash_all(hasher, &Globs::new(&spec.workspace, &[])?.walk(&self.root, true)?)?;
        // `NAME*` stands for every variable whose name starts with `NAME`.
        let env_inputs = spec
            .env_inputs
            .iter()
            .flat_map(|v| match v.strip_suffix('*') {
                Some(prefix) => std::env::vars()
                    .filter(|(k, _)| k.starts_with(prefix))
                    .map(|(k, val)| (k, Some(val)))
                    .collect::<Vec<_>>(),
                None => vec![(v.clone(), std::env::var(v).ok())],
            })
            .map(|(k, val)| (k, val.map(|val| files::hash_bytes(val.as_bytes()))))
            .collect();
        let tools = spec.tools.iter().map(|t| (t.clone(), files::tool_fingerprint(t, &self.root))).collect();
        let env = self
            .env
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "GIANT_ROOT" | "GIANT_PACKAGE_DIR"))
            .map(|(k, v)| (k.clone(), files::hash_bytes(v.as_bytes())))
            .collect();
        Ok(KeyParts {
            command: self.steps.clone(),
            shell: self.shell.clone(),
            args: self.args.clone(),
            cwd: self.cwd.clone(),
            env,
            env_inputs,
            tools,
            files,
            workspace,
            deps,
            exists: spec.exists.clone(),
            outputs: spec.outputs.clone(),
        })
    }
}

/// Split a task's `inputs` into workspace-relative include and `!exclude`
/// patterns, and the `$VARIABLES` it reads.
pub fn split_inputs(inputs: &[String], pkg: &RelPath) -> Result<(Vec<String>, Vec<String>, Vec<String>)> {
    let (mut inc, mut exc, mut vars) = (Vec::new(), Vec::new(), Vec::new());
    for i in inputs {
        if let Some(var) = i.strip_prefix('$') {
            vars.push(var.to_string());
        } else if let Some(ex) = i.strip_prefix('!') {
            exc.push(files::to_workspace_pattern(ex, pkg)?);
        } else {
            inc.push(files::to_workspace_pattern(i, pkg)?);
        }
    }
    Ok((inc, exc, vars))
}

/// The ingredients of an action key, kept so a miss can be explained.
/// Environment values are stored hashed so secrets don't end up on disk.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyParts {
    pub command: Vec<Step>,
    pub shell: Vec<String>,
    pub args: Vec<String>,
    pub cwd: RelPath,
    pub env: BTreeMap<String, String>,
    pub env_inputs: BTreeMap<String, Option<String>>,
    /// `tools`; left out when empty, so keys of tasks without them don't change.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, String>,
    pub files: BTreeMap<RelPath, String>,
    /// `[workspace] inputs`; empty for most, and then left out so keys don't change.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace: BTreeMap<RelPath, String>,
    pub deps: BTreeMap<String, String>,
    pub outputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exists: Option<Step>,
}

impl KeyParts {
    pub fn key(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(KEY_VERSION.as_bytes());
        h.update(&serde_json::to_vec(self).expect("key parts serialize"));
        h.finalize().to_hex().to_string()
    }

    /// The narrowed variant used with dep files: content hashes only for files
    /// the tool reported reading, paths only for the rest (so an added or
    /// removed file still counts as a change).
    pub fn narrowed(&self, read: &BTreeSet<RelPath>) -> KeyParts {
        let mut n = self.clone();
        for (path, hash) in n.files.iter_mut() {
            if !read.contains(path) {
                hash.clear();
            }
        }
        n
    }

    /// Human-readable differences from `old` to `self`.
    pub fn diff(&self, old: &KeyParts) -> Vec<String> {
        let mut out = Vec::new();
        if self.command != old.command {
            out.push("command changed".into());
        }
        if self.shell != old.shell {
            out.push("shell changed".into());
        }
        if self.args != old.args {
            out.push(format!("arguments changed: {:?} -> {:?}", old.args, self.args));
        }
        if self.cwd != old.cwd {
            out.push("working directory changed".into());
        }
        if self.outputs != old.outputs {
            out.push("declared outputs changed".into());
        }
        if self.exists != old.exists {
            out.push("exists check changed".into());
        }
        diff_maps(&old.env, &self.env, "env ", &mut out);
        let fmt_opt = |o: &Option<String>| o.clone().unwrap_or_else(|| "<unset>".into());
        let old_e: BTreeMap<_, _> = old.env_inputs.iter().map(|(k, v)| (k.clone(), fmt_opt(v))).collect();
        let new_e: BTreeMap<_, _> = self.env_inputs.iter().map(|(k, v)| (k.clone(), fmt_opt(v))).collect();
        diff_maps(&old_e, &new_e, "env input $", &mut out);
        diff_maps(&old.files, &self.files, "file ", &mut out);
        diff_maps(&old.tools, &self.tools, "tool ", &mut out);
        diff_maps(&old.workspace, &self.workspace, "workspace input ", &mut out);
        diff_maps(&old.deps, &self.deps, "dependency output ", &mut out);
        out
    }
}

fn diff_maps<K: Ord + std::fmt::Display>(
    old: &BTreeMap<K, String>,
    new: &BTreeMap<K, String>,
    what: &str,
    out: &mut Vec<String>,
) {
    for (k, v) in new {
        match old.get(k) {
            None => out.push(format!("{what}{k} added")),
            Some(o) if o != v => out.push(format!("{what}{k} changed")),
            Some(_) => {}
        }
    }
    for k in old.keys().filter(|k| !new.contains_key(*k)) {
        out.push(format!("{what}{k} removed"));
    }
}

/// What we remember locally about a task's last successful run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastRun {
    pub label: String,
    pub key: String,
    pub output_digest: String,
    pub parts: KeyParts,
    /// Files the dep file said were read, if the task has one.
    #[serde(default)]
    pub read: Option<BTreeSet<RelPath>>,
    /// Hash of the run's log in the CAS.
    #[serde(default)]
    pub log: Option<String>,
}

fn state_path(state_dir: &Path, label: &Label) -> PathBuf {
    files::label_file(&state_dir.join("runs"), label)
}

/// The output of the last time a task ran with its output captured, for `giant log`.
/// A cache hit removes it, since the cached run's log describes the outputs then.
pub fn log_path(state_dir: &Path, label: &Label) -> PathBuf {
    files::label_file(&state_dir.join("logs"), label)
}

impl LastRun {
    pub fn load(state_dir: &Path, label: &Label) -> Option<LastRun> {
        let bytes = std::fs::read(state_path(state_dir, label)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, state_dir: &Path, label: &Label) -> Result<()> {
        files::write_atomic(&state_path(state_dir, label), &serde_json::to_vec_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> KeyParts {
        KeyParts {
            command: vec![Step::Shell("make".into())],
            files: [("a".into(), "1".to_string()), ("b".into(), "2".to_string())].into(),
            ..Default::default()
        }
    }

    #[test]
    fn key_is_stable_and_sensitive() {
        let a = parts();
        assert_eq!(a.key(), parts().key());
        let mut b = parts();
        b.files.insert("a".into(), "9".into());
        assert_ne!(a.key(), b.key());
    }

    #[test]
    fn diff_explains() {
        let old = parts();
        let mut new = parts();
        new.files.insert("a".into(), "9".into());
        new.files.remove("b");
        new.files.insert("c".into(), "3".into());
        new.command = vec![Step::Shell("make all".into())];
        new.env_inputs.insert("TAG".into(), None);
        assert_eq!(
            new.diff(&old),
            ["command changed", "env input $TAG added", "file a changed", "file c added", "file b removed"]
        );
        assert!(old.diff(&old).is_empty());
    }

    #[test]
    fn narrowing_keeps_paths() {
        let p = parts();
        let read: BTreeSet<RelPath> = ["a".into()].into();
        let mut changed_unread = parts();
        changed_unread.files.insert("b".into(), "changed".into());
        assert_eq!(p.narrowed(&read).key(), changed_unread.narrowed(&read).key());
        let mut added = parts();
        added.files.insert("new".into(), "x".into());
        assert_ne!(p.narrowed(&read).key(), added.narrowed(&read).key());
    }
}
