//! Workspace discovery: finding the root, loading packages lazily, resolving
//! task references to labels.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::cache::Store;
use crate::config::{self, Config, TaskConfig, WorkspaceConfig};
use crate::files::Hasher;
use crate::label::{self, Label, TaskRef};
use crate::rules::Rules;

pub struct Package {
    pub rel: String,
    pub dir: PathBuf,
    pub env: BTreeMap<String, String>,
    pub tasks: BTreeMap<String, Rc<TaskConfig>>,
    aliases: HashMap<String, String>,
}

impl Package {
    pub fn task(&self, name: &str) -> Option<(&str, &Rc<TaskConfig>)> {
        let name = self.aliases.get(name).map_or(name, String::as_str);
        self.tasks.get_key_value(name).map(|(k, v)| (k.as_str(), v))
    }
}

pub struct Workspace {
    pub root: PathBuf,
    pub settings: WorkspaceConfig,
    packages: RefCell<HashMap<String, Option<Rc<Package>>>>,
    scanned: RefCell<Option<Vec<String>>>,
    expanded: RefCell<HashMap<Label, Rc<TaskConfig>>>,
    store: OnceCell<Arc<Store>>,
    hasher: OnceCell<Arc<Hasher>>,
}

impl Workspace {
    /// Find the workspace containing `cwd`.
    ///
    /// The root is the nearest ancestor whose `giant.toml` has a `[workspace]`
    /// table; failing that, the outermost `giant.toml`. The search never goes
    /// above a VCS root (`.git` or `.jj`).
    pub fn discover(cwd: &Path) -> Result<Workspace> {
        let mut outermost: Option<(PathBuf, Config)> = None;
        for dir in cwd.ancestors() {
            let file = dir.join(config::FILE_NAME);
            if file.is_file() {
                let cfg = Config::load(&file)?;
                if cfg.workspace.is_some() {
                    return Self::from_root(dir.to_path_buf(), cfg);
                }
                outermost = Some((dir.to_path_buf(), cfg));
            }
            if is_vcs_root(dir) {
                break;
            }
        }
        match outermost {
            Some((root, cfg)) => Self::from_root(root, cfg),
            None => bail!(
                "no {} found in {} or its parents\n  hint: run `giant init` to create one",
                config::FILE_NAME,
                cwd.display()
            ),
        }
    }

    fn from_root(root: PathBuf, mut cfg: Config) -> Result<Workspace> {
        let settings = cfg.workspace.take().unwrap_or_default();
        let ws = Workspace {
            root,
            settings,
            packages: RefCell::default(),
            scanned: RefCell::default(),
            expanded: RefCell::default(),
            store: OnceCell::new(),
            hasher: OnceCell::new(),
        };
        let pkg = ws.build_package(String::new(), cfg)?;
        ws.packages.borrow_mut().insert(String::new(), Some(Rc::new(pkg)));
        Ok(ws)
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root.join(".giant")
    }

    /// The cache store: `[workspace.cache]` settings, `GIANT_REMOTE_CACHE`
    /// overriding the remote.
    pub fn store(&self) -> Arc<Store> {
        self.store
            .get_or_init(|| {
                let c = &self.settings.cache;
                let dir = c.dir.as_ref().map_or_else(Store::default_dir, |d| self.root.join(d));
                let remote =
                    std::env::var("GIANT_REMOTE_CACHE").ok().or_else(|| c.remote.clone()).filter(|r| !r.is_empty());
                Arc::new(Store::open(dir, remote, c.upload.unwrap_or(true)))
            })
            .clone()
    }

    pub fn hasher(&self) -> Arc<Hasher> {
        self.hasher.get_or_init(|| Arc::new(Hasher::load(&self.root, &self.state_dir()))).clone()
    }

    pub fn shell(&self) -> Vec<String> {
        self.settings.shell.clone().unwrap_or_else(|| vec!["sh".into(), "-eu".into(), "-c".into()])
    }

    pub fn root_package(&self) -> Rc<Package> {
        self.package("").ok().flatten().expect("root package is loaded at startup")
    }

    /// The package with workspace-relative path `rel`, if it has a `giant.toml`.
    pub fn package(&self, rel: &str) -> Result<Option<Rc<Package>>> {
        if let Some(p) = self.packages.borrow().get(rel) {
            return Ok(p.clone());
        }
        let file = self.root.join(rel).join(config::FILE_NAME);
        let pkg = if file.is_file() {
            let cfg = Config::load(&file)?;
            if cfg.workspace.is_some() {
                bail!("{}: `[workspace]` is only allowed in the root giant.toml", file.display());
            }
            Some(Rc::new(self.build_package(rel.to_string(), cfg)?))
        } else {
            None
        };
        self.packages.borrow_mut().insert(rel.to_string(), pkg.clone());
        Ok(pkg)
    }

    fn build_package(&self, rel: String, cfg: Config) -> Result<Package> {
        let dir = self.root.join(&rel);
        let mut env = BTreeMap::new();
        if let Some(dotenv) = &cfg.dotenv {
            let path = dir.join(dotenv);
            let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            env.extend(parse_dotenv(&text));
        }
        env.extend(cfg.env);
        let mut tasks = BTreeMap::new();
        let mut aliases = HashMap::new();
        for (name, entry) in cfg.task {
            let t = entry.into_config();
            for a in &t.aliases {
                if let Some(prev) = aliases.insert(a.clone(), name.clone()) {
                    bail!("alias `{a}` is used by both `{prev}` and `{name}`");
                }
            }
            tasks.insert(name, Rc::new(t));
        }
        if let Some(a) = aliases.keys().find(|a| tasks.contains_key(*a)) {
            bail!("alias `{a}` in //{rel} shadows a task with the same name");
        }
        Ok(Package { rel, dir, env, tasks, aliases })
    }

    /// The package containing `cwd`: the nearest ancestor with a `giant.toml`.
    pub fn context_package(&self, cwd: &Path) -> Result<String> {
        let rel = cwd.strip_prefix(&self.root).unwrap_or(Path::new(""));
        let mut rel = path_to_rel(rel);
        loop {
            if self.package(&rel)?.is_some() {
                return Ok(rel);
            }
            match rel.rfind('/') {
                Some(i) => rel.truncate(i),
                None if rel.is_empty() => return Ok(rel),
                None => rel.clear(),
            }
        }
    }

    /// Every package in the workspace, sorted. Walks the tree once, honouring
    /// `.gitignore`.
    pub fn all_packages(&self) -> Result<Vec<Rc<Package>>> {
        if self.scanned.borrow().is_none() {
            let mut rels = Vec::new();
            let walker = ignore::WalkBuilder::new(&self.root)
                .hidden(false)
                .filter_entry(|e| !matches!(e.file_name().to_str(), Some(".git" | ".jj" | ".giant")))
                .build();
            for entry in walker {
                let entry = entry?;
                if entry.file_name() == config::FILE_NAME && entry.file_type().is_some_and(|t| t.is_file()) {
                    let dir = entry.path().parent().unwrap_or(&self.root);
                    rels.push(path_to_rel(dir.strip_prefix(&self.root).unwrap_or(Path::new(""))));
                }
            }
            rels.sort();
            *self.scanned.borrow_mut() = Some(rels);
        }
        let rels = self.scanned.borrow().clone().unwrap_or_default();
        rels.iter().filter_map(|r| self.package(r).transpose()).collect()
    }

    /// Look up a single label. Rule-backed tasks come back expanded.
    pub fn task(&self, label: &Label) -> Result<Rc<TaskConfig>> {
        let pkg = self.package(&label.pkg)?.with_context(|| format!("no package `//{}`", label.pkg))?;
        let Some(t) = pkg.tasks.get(&label.name) else { bail!("{}", unknown_task(&label.name, &pkg)) };
        if t.rule.is_none() {
            return Ok(t.clone());
        }
        if let Some(t) = self.expanded.borrow().get(label) {
            return Ok(t.clone());
        }
        let rules = Rules::new(self.root.clone(), self.state_dir(), self.store(), self.hasher());
        let t = Rc::new(rules.expand(label, t)?);
        self.expanded.borrow_mut().insert(label.clone(), t.clone());
        Ok(t)
    }

    /// Resolve a reference to concrete labels.
    ///
    /// `default_name` fills in `//pkg` without a task name (used for deps, where
    /// it means "the same task in that package"). With `fallback_root`, a bare
    /// name not found in `ctx` is looked up in the root package as well.
    pub fn resolve(
        &self,
        r: &TaskRef,
        ctx: &str,
        default_name: Option<&str>,
        fallback_root: bool,
    ) -> Result<Vec<Label>> {
        match r {
            TaskRef::Name(name) => {
                let pkg = self.package(ctx)?.with_context(|| format!("no package `//{ctx}`"))?;
                if let Some((n, _)) = pkg.task(name) {
                    return Ok(vec![Label::new(ctx, n)]);
                }
                if fallback_root
                    && !ctx.is_empty()
                    && let Some((n, _)) = self.root_package().task(name)
                {
                    return Ok(vec![Label::new("", n)]);
                }
                bail!("{}", unknown_task(name, &pkg))
            }
            TaskRef::Exact { pkg, name } => {
                let Some(name) = name.as_deref().or(default_name) else {
                    bail!("`//{pkg}` needs a task name, e.g. `//{pkg}:build`");
                };
                let p = self.package(pkg)?.with_context(|| {
                    format!("no package `//{pkg}` (no {} in {})", config::FILE_NAME, self.root.join(pkg).display())
                })?;
                match p.task(name) {
                    Some((n, _)) => Ok(vec![Label::new(pkg.clone(), n)]),
                    None => bail!("{}", unknown_task(name, &p)),
                }
            }
            TaskRef::Recursive { pkg, name } => {
                let labels: Vec<Label> = self
                    .all_packages()?
                    .iter()
                    .filter(|p| label::is_under(&p.rel, pkg))
                    .filter_map(|p| p.task(name).map(|(n, _)| Label::new(p.rel.clone(), n)))
                    .collect();
                if labels.is_empty() {
                    bail!("no task `{name}` in any package under //{pkg}");
                }
                Ok(labels)
            }
        }
    }
}

pub fn is_vcs_root(dir: &Path) -> bool {
    dir.join(".git").exists() || dir.join(".jj").exists()
}

pub fn path_to_rel(p: &Path) -> String {
    p.components().filter_map(|c| c.as_os_str().to_str()).collect::<Vec<_>>().join("/")
}

fn unknown_task(name: &str, pkg: &Package) -> String {
    let mut msg = format!("no task `{name}` in //{}", pkg.rel);
    let close: Vec<&str> =
        pkg.tasks.keys().map(String::as_str).filter(|t| edit_distance(t, name) <= 2.max(name.len() / 3)).collect();
    if !close.is_empty() {
        msg += &format!(
            "\n  hint: did you mean {}?",
            close.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(", ")
        );
    } else if !pkg.tasks.is_empty() {
        msg += "\n  hint: `giant list` shows the available tasks";
    }
    msg
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Parse a `.env` file: `KEY=VALUE` lines, optional `export`, `#` comments,
/// single or double quoted values.
pub fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let l = l.strip_prefix("export ").unwrap_or(l);
            let (k, v) = l.split_once('=')?;
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(v);
            Some((k.trim().to_string(), v.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn discovers_workspace_root_and_packages() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "giant.toml", "[workspace]\n[task]\nhello = 'echo hi'\n");
        write(root, "svc/api/giant.toml", "[task]\nbuild = 'echo b'\ntest = 'echo t'\n");
        write(root, "libs/auth/giant.toml", "[task]\ntest = 'echo t'\n");
        fs::create_dir_all(root.join("svc/api/src")).unwrap();

        let ws = Workspace::discover(&root.join("svc/api/src")).unwrap();
        assert_eq!(ws.root, root);
        assert_eq!(ws.context_package(&root.join("svc/api/src")).unwrap(), "svc/api");
        assert_eq!(ws.context_package(&root.join("svc")).unwrap(), "");

        let r = |s: &str, ctx: &str| ws.resolve(&label::parse_ref(s, ctx).unwrap(), ctx, None, true);
        assert_eq!(r("build", "svc/api").unwrap(), vec![Label::new("svc/api", "build")]);
        assert_eq!(r("hello", "svc/api").unwrap(), vec![Label::new("", "hello")]);
        assert_eq!(r("//...:test", "").unwrap(), vec![Label::new("libs/auth", "test"), Label::new("svc/api", "test")]);
        let err = r("buld", "svc/api").unwrap_err().to_string();
        assert!(err.contains("did you mean `build`"), "{err}");
        assert!(r("//nope:x", "").is_err());
    }

    #[test]
    fn outermost_config_without_workspace_table() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "giant.toml", "[task]\na = 'x'\n");
        write(tmp.path(), "sub/giant.toml", "[task]\nb = 'x'\n");
        let ws = Workspace::discover(&tmp.path().join("sub")).unwrap();
        assert_eq!(ws.root, tmp.path());
    }

    #[test]
    fn stops_at_vcs_root() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "giant.toml", "[task]\na = 'x'\n");
        fs::create_dir_all(tmp.path().join("repo/.git")).unwrap();
        assert!(Workspace::discover(&tmp.path().join("repo")).is_err());
    }

    #[test]
    fn aliases_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "giant.toml", "[task.build]\nrun = 'x'\naliases = ['b']\n");
        let ws = Workspace::discover(tmp.path()).unwrap();
        let labels = ws.resolve(&TaskRef::Name("b".into()), "", None, false).unwrap();
        assert_eq!(labels, vec![Label::new("", "build")]);
    }

    #[test]
    fn dotenv() {
        let parsed = parse_dotenv("# c\nexport A=1\nB=\"two words\"\nC='x'\n\nbad\n");
        assert_eq!(parsed, vec![("A".into(), "1".into()), ("B".into(), "two words".into()), ("C".into(), "x".into())]);
    }

    #[test]
    fn distance() {
        assert_eq!(edit_distance("build", "buld"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
    }
}
