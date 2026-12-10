//! The `giant.toml` schema.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const FILE_NAME: &str = "giant.toml";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Present only in the workspace root.
    pub workspace: Option<WorkspaceConfig>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// A `.env`-style file loaded into the environment of this package's tasks.
    pub dotenv: Option<String>,
    /// Tasks `giant init` should not add again (`"*"` for all of them).
    #[serde(default)]
    pub ignore_discovered: Vec<String>,
    #[serde(default)]
    pub task: BTreeMap<String, TaskEntry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub shell: Option<Vec<String>>,
    pub jobs: Option<usize>,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub events: EventsConfig,
    /// Inputs of every cached task, like toolchain lock files: workspace-relative
    /// paths or globs, and `$VAR` for environment variables.
    #[serde(default)]
    pub inputs: Vec<String>,
    /// Extra discoverers for `giant init`, as `path.star:function`.
    #[serde(default)]
    pub discover: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    /// Local cache directory. Defaults to `$XDG_CACHE_HOME/giant`.
    pub dir: Option<String>,
    /// HTTP cache base URL (`GET`/`PUT` of `ac/<key>` and `cas/<hash>.zst`).
    pub remote: Option<String>,
    /// Upload to the remote cache. Defaults to true; set false for read-only.
    pub upload: Option<bool>,
    /// Point go (GOCACHEPROG) and sccache at the remote cache too.
    pub compilers: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsConfig {
    #[serde(default)]
    pub sinks: Vec<String>,
}

/// `[task]` entries are either a bare command string or a full table.
#[derive(Debug)]
pub enum TaskEntry {
    Short(String),
    Full(Box<TaskConfig>),
}

impl<'de> Deserialize<'de> for TaskEntry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Going through a Value keeps the field-level error messages that an
        // untagged enum would swallow.
        match toml::Value::deserialize(d)? {
            toml::Value::String(s) => Ok(TaskEntry::Short(s)),
            v @ toml::Value::Table(_) => {
                TaskConfig::deserialize(v).map(|c| TaskEntry::Full(Box::new(c))).map_err(serde::de::Error::custom)
            }
            other => Err(serde::de::Error::custom(format!(
                "a task is a command string or a table, found {}",
                other.type_str()
            ))),
        }
    }
}

/// Unknown keys land in `attrs`; they are an error unless the task uses a rule.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct TaskConfig {
    #[serde(alias = "desc")]
    pub description: Option<String>,
    pub run: Option<Run>,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Allowed values per argument: `choices = { env = ["staging", "prod"] }`.
    #[serde(default)]
    pub choices: BTreeMap<String, Vec<String>>,
    /// Ask before running, e.g. `confirm = "Deploy to {{env}}?"`.
    pub confirm: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub dir: Option<String>,
    pub shell: Option<Vec<String>>,
    /// Globs (relative to the package; `//` for workspace-relative), `!glob` to
    /// exclude, `$NAME` for environment variables.
    pub inputs: Option<Vec<String>>,
    /// Programs the task runs, each `name` or `name args`: their identity is part of the key.
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    /// Make-style dep file the command writes, listing the files it read.
    pub depfile: Option<String>,
    /// A command that succeeds when the task's result already exists elsewhere,
    /// like an image in a registry tagged with `$GIANT_KEY`. Checked on a cache miss.
    pub exists: Option<String>,
    /// `cache = false`: always run, even with inputs (live or flaky tests).
    pub cache: Option<bool>,
    /// Run with the terminal attached and nothing else running alongside.
    #[serde(default)]
    pub interactive: bool,
    /// How many of the `-j` slots the task takes.
    pub cpus: Option<Cpus>,
    /// Run together with other tasks of the same group that miss the cache at
    /// the same time, as one command.
    pub batch: Option<Batch>,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Rule-backed task: the rule fills in run/inputs/outputs.
    pub rule: Option<String>,
    /// Free-form attributes passed to the rule.
    #[serde(flatten)]
    pub attrs: BTreeMap<String, toml::Value>,
}

/// `batch = { group = "cargo-test", run = ["cargo", "test"], each = ["-p", "api"] }`:
/// the batch runs `run`, then every member's `each`, then `after`.
#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub group: String,
    pub run: Vec<String>,
    pub each: Vec<String>,
    #[serde(default)]
    pub after: Vec<String>,
    /// The name `failed` gives this task.
    pub id: Option<String>,
    pub failed: Option<Failed>,
}

/// How to tell from a failed batch's output which tasks failed, so the others
/// pass without running again: `pattern` matches a failure's line and captures
/// a task's `id`. The tasks it doesn't name passed, unless the exit code isn't
/// one `exit` lists or a line matches `stopped`: then the tool stopped early,
/// and they run again together.
#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Failed {
    pub pattern: String,
    #[serde(default)]
    pub exit: Vec<i32>,
    pub stopped: Option<String>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(untagged)]
pub enum Run {
    Script(String),
    Steps(Vec<Step>),
}

#[derive(Debug, Clone, Copy)]
pub enum Cpus {
    Count(usize),
    All,
}

impl<'de> Deserialize<'de> for Cpus {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Count(usize),
            Name(String),
        }
        match Raw::deserialize(d)? {
            Raw::Count(n) if n > 0 => Ok(Cpus::Count(n)),
            Raw::Name(s) if s == "all" => Ok(Cpus::All),
            _ => Err(serde::de::Error::custom("`cpus` must be a positive number or \"all\"")),
        }
    }
}

/// One command: a shell script, or an argument list run without a shell.
#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(untagged)]
pub enum Step {
    Shell(String),
    Argv(Vec<String>),
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Step::Shell(s) => f.write_str(s.trim()),
            Step::Argv(a) => f.write_str(&shell_words::join(a)),
        }
    }
}

impl Run {
    pub fn steps(&self) -> Vec<Step> {
        match self {
            Run::Script(s) => vec![Step::Shell(s.clone())],
            Run::Steps(v) => v.clone(),
        }
    }
}

impl TaskConfig {
    /// Whether results are cached. Rule tasks count once expanded.
    pub fn cached(&self) -> bool {
        self.inputs.is_some() && self.cache != Some(false)
    }
}

impl TaskEntry {
    pub fn into_config(self) -> TaskConfig {
        match self {
            TaskEntry::Short(run) => TaskConfig { run: Some(Run::Script(run)), ..Default::default() },
            TaskEntry::Full(c) => *c,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Config> {
        let cfg: Config = toml::from_str(text).map_err(|e| anyhow::anyhow!("{}", e.to_string().trim_end()))?;
        if cfg.workspace.iter().flat_map(|w| &w.inputs).any(|i| i.starts_with('!')) {
            bail!("`[workspace] inputs` can't exclude files with `!`");
        }
        for (name, entry) in &cfg.task {
            if name.contains([':', '/', '#']) || name.contains(char::is_whitespace) {
                bail!("invalid task name `{name}`: no `:`, `/`, `#` or spaces");
            }
            if let TaskEntry::Full(t) = entry {
                if t.rule.is_none() && !t.attrs.is_empty() {
                    let keys: Vec<_> = t.attrs.keys().map(String::as_str).collect();
                    bail!("task `{name}`: unknown field(s) {}", keys.join(", "));
                }
                if t.run.is_none() && t.rule.is_none() && t.deps.is_empty() {
                    bail!("task `{name}` needs `run`, `rule` or `deps`");
                }
                if !t.outputs.is_empty() && t.inputs.is_none() && t.rule.is_none() {
                    bail!("task `{name}` has outputs but no inputs; add `inputs` so it can be cached");
                }
                if t.exists.is_some() && (t.inputs.is_none() || !t.outputs.is_empty()) && t.rule.is_none() {
                    bail!("task `{name}`: `exists` needs `inputs` and no `outputs`");
                }
                if let Some(b) = &t.batch {
                    if t.inputs.is_none() && t.rule.is_none() {
                        bail!("task `{name}`: `batch` needs `inputs`, since each task is cached on its own");
                    }
                    if b.group.is_empty() || b.run.is_empty() {
                        bail!("task `{name}`: `batch` needs a `group` and a `run`");
                    }
                }
            }
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_full_tasks() {
        let cfg = Config::parse(
            r#"
            [task]
            fmt = "cargo fmt"

            [task.build]
            run = ["cargo build", "echo done"]
            deps = [":fmt"]
            inputs = ["src/**"]
            outputs = ["target/x"]
            "#,
        )
        .unwrap();
        assert_eq!(cfg.task.len(), 2);
        let mut tasks = cfg.task.into_iter();
        let (_, build) = tasks.next().unwrap();
        let build = build.into_config();
        assert_eq!(build.run.unwrap().steps().len(), 2);
        assert_eq!(build.deps, vec![":fmt"]);
        let (_, fmt) = tasks.next().unwrap();
        assert_eq!(fmt.into_config().run.unwrap().steps(), [Step::Shell("cargo fmt".into())]);
    }

    #[test]
    fn unknown_field_without_rule_is_error() {
        let err = Config::parse("[task.a]\nrun = 'x'\nimputs = []\n").unwrap_err();
        assert!(format!("{err:#}").contains("imputs"), "{err:#}");
    }

    #[test]
    fn workspace_inputs_cant_exclude() {
        assert!(Config::parse("[workspace]\ninputs = ['!a']\n").is_err());
    }

    #[test]
    fn rule_attrs_are_kept() {
        let cfg = Config::parse("[task.a]\nrule = 'rust_binary'\ncrate = 'api'\n").unwrap();
        let t = cfg.task.into_values().next().unwrap().into_config();
        assert_eq!(t.attrs["crate"].as_str(), Some("api"));
    }

    #[test]
    fn task_needs_something_to_do() {
        assert!(Config::parse("[task.a]\ndescription = 'x'\n").is_err());
    }

    #[test]
    fn task_names_stay_addressable() {
        for bad in ["a:b", "a/b", "a#b", "\"a b\""] {
            assert!(Config::parse(&format!("[task]\n{bad} = 'x'\n")).is_err(), "{bad}");
        }
    }

    #[test]
    fn outputs_need_inputs() {
        assert!(Config::parse("[task.a]\nrun = 'x'\noutputs = ['o']\n").is_err());
    }

    #[test]
    fn exists_needs_inputs_and_no_outputs() {
        assert!(Config::parse("[task.a]\nrun = 'x'\nexists = 'y'\n").is_err());
        assert!(Config::parse("[task.a]\nrun = 'x'\nexists = 'y'\ninputs = []\noutputs = ['o']\n").is_err());
        assert!(Config::parse("[task.a]\nrun = 'x'\nexists = 'y'\ninputs = []\n").is_ok());
    }

    #[test]
    fn batch_needs_inputs_a_group_and_a_run() {
        let b = "batch = { group = 'g', run = ['t'], each = ['a'] }";
        assert!(Config::parse(&format!("[task.a]\nrun = 'x'\n{b}\n")).is_err());
        assert!(Config::parse(&format!("[task.a]\nrun = 'x'\ninputs = []\n{b}\n")).is_ok());
        assert!(
            Config::parse("[task.a]\nrun = 'x'\ninputs = []\nbatch = { group = '', run = ['t'], each = [] }\n")
                .is_err()
        );
        assert!(
            Config::parse("[task.a]\nrun = 'x'\ninputs = []\nbatch = { group = 'g', run = [], each = [] }\n").is_err()
        );
        assert!(Config::parse("[task.a]\nrun = 'x'\ninputs = []\nbatch = { group = 'g', run = ['t'] }\n").is_err());
    }

    #[test]
    fn workspace_section() {
        let cfg = Config::parse("[workspace]\njobs = 3\n[workspace.cache]\nremote = 'http://x'\n").unwrap();
        let ws = cfg.workspace.unwrap();
        assert_eq!(ws.jobs, Some(3));
        assert_eq!(ws.cache.remote.as_deref(), Some("http://x"));
    }
}
