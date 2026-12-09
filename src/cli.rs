//! Command-line interface.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser, Subcommand};

use crate::args;
use crate::events::{self, Bus};
use crate::exec;
use crate::job::{Job, KeyParts, LastRun};
use crate::label::{self, Label, TaskRef};
use crate::plan::{Plan, Request};
use crate::query;
use crate::relpath::RelPath;
use crate::ui::{self, Style, Verbosity};
use crate::workspace::Workspace;

#[derive(Parser)]
#[command(
    name = "giant",
    version,
    about = "Run tasks. Cache them when you declare inputs and outputs.",
    allow_external_subcommands = true,
    disable_help_subcommand = true,
    after_help = "Run `giant` with no arguments to list tasks, or `giant <task> [args]` to run one."
)]
struct Cli {
    /// Run this many tasks at once [default: number of CPUs]
    #[arg(short, long, global = true)]
    jobs: Option<usize>,
    /// Ignore the cache and run everything
    #[arg(short, long, global = true)]
    force: bool,
    /// Run cached tasks anyway and fail those whose outputs differ from the cache
    #[arg(long, global = true, conflicts_with = "force")]
    verify: bool,
    /// Keep going after a failure, running tasks that don't depend on it
    #[arg(short, long, global = true)]
    keep_going: bool,
    /// Only print errors
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,
    /// Print every task's output as it comes, instead of a live status
    #[arg(long, global = true)]
    stream: bool,
    /// No progress line after each task in streamed output
    #[arg(long, global = true, env = "GIANT_NO_PROGRESS", value_parser = clap::builder::FalseyValueParser::new())]
    no_progress: bool,
    /// Print commands and cache decisions
    #[arg(short, long, global = true)]
    verbose: bool,
    /// Write the event stream as JSON lines (`-` for stdout, or a file path)
    #[arg(long, global = true, value_name = "SINK")]
    events: Vec<String>,
    /// Answer yes to `confirm` prompts
    #[arg(short, long, global = true)]
    yes: bool,
    /// Show what would run without running it
    #[arg(short = 'n', long, global = true)]
    dry_run: bool,
    /// Run as if started in this directory
    #[arg(short = 'C', long = "directory", global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    /// Use the built-in command even if a task has the same name
    #[arg(long, global = true)]
    builtin: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run tasks (use when a task name clashes with a built-in command)
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        tasks: Vec<String>,
    },
    /// List tasks
    #[command(alias = "ls")]
    List {
        /// Every package in the workspace, not just this one
        #[arg(short, long)]
        all: bool,
    },
    /// Explain why a task would run (or why it wouldn't)
    Why { task: String },
    /// Show the output of a task's last run
    Log { task: String },
    /// Query the task graph: `deps(x)`, `rdeps(x)`, or a task pattern
    Query { expr: String },
    /// Print the task graph
    Graph {
        /// Tasks to start from [default: every task]
        tasks: Vec<String>,
        #[arg(long, default_value = "tree", value_parser = ["tree", "dot", "mermaid"])]
        format: String,
    },
    /// Tasks affected by changes since a revision
    Affected {
        /// Base revision (jj revset or git ref)
        #[arg(long, default_value = "main")]
        since: String,
        /// Run the affected tasks instead of listing them
        #[arg(long)]
        run: bool,
        /// Only tasks with these names, e.g. `test`
        names: Vec<String>,
    },
    /// Inspect or clear the cache
    Cache {
        #[command(subcommand)]
        cmd: CacheCmd,
    },
    /// Run tasks, and again whenever the files they read change
    Watch {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        tasks: Vec<String>,
    },
    /// Print a shell completion script, e.g. `giant completions zsh`
    Completions {
        #[arg(value_parser = ["bash", "zsh", "fish", "nu"])]
        shell: String,
    },
    /// Completion candidates, one `name\tdescription` per line
    #[command(name = "__complete", hide = true)]
    Complete,
    /// Create a giant.toml and add the tasks discoverers find, e.g. `giant init go`
    Init {
        /// Run only these discoverers
        names: Vec<String>,
        /// Report missing tasks instead of adding them; exit 1 if any
        #[arg(long)]
        check: bool,
    },
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Subcommand)]
enum CacheCmd {
    /// Entry counts and size
    Stats,
    /// Delete the local cache
    Clean,
    /// Evict old and least recently used entries
    Gc {
        /// Shrink the cache to this size, e.g. `10G`, `500M`
        #[arg(long, value_parser = parse_size)]
        max_size: Option<u64>,
        /// Evict entries unused for this long, e.g. `30d`, `12h`
        #[arg(long, value_parser = parse_age, default_value = "30d")]
        max_age: std::time::Duration,
        /// Trim this directory instead of the workspace's cache, e.g. a cache server's
        #[arg(long = "dir")]
        dir: Option<PathBuf>,
    },
    /// Print the cache directory
    Dir,
    /// Be go's build cache: GOCACHEPROG="giant cache gocacheprog"
    Gocacheprog,
    /// Serve the local cache over HTTP, for use as a shared remote cache
    Serve {
        #[arg(long, default_value = "127.0.0.1:7878")]
        addr: String,
        /// Directory to serve [default: the local cache directory]
        #[arg(long = "dir")]
        dir: Option<PathBuf>,
        /// Require `Authorization: Bearer <token>` (clients set GIANT_CACHE_TOKEN)
        #[arg(long, env = "GIANT_CACHE_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Also accept this token, for reading only
        #[arg(long, env = "GIANT_CACHE_READ_TOKEN", hide_env_values = true, requires = "token")]
        read_token: Option<String>,
    },
}

/// Flags that take a separate value, so the word after them isn't a command.
const VALUE_FLAGS: [&str; 5] = ["-j", "--jobs", "--events", "-C", "--directory"];

/// Built-in command names and aliases.
fn builtins() -> Vec<String> {
    Cli::command()
        .get_subcommands()
        .flat_map(|c| std::iter::once(c.get_name().to_string()).chain(c.get_all_aliases().map(str::to_string)))
        .collect()
}

/// Index of the first word that isn't a flag or a flag's value.
fn first_word(argv: &[String]) -> Option<usize> {
    let mut i = 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            return None;
        }
        if !a.starts_with('-') {
            return Some(i);
        }
        i += if VALUE_FLAGS.contains(&a) { 2 } else { 1 };
    }
    None
}

/// Does the workspace around `dir` define a task named `name` where a bare
/// name would find it (the current package or the root)?
fn is_task_name(dir: &Path, name: &str) -> bool {
    let Ok(ws) = Workspace::discover(dir) else { return false };
    ws.context_package(dir).is_ok_and(|ctx| is_task(&ws, &ctx, name))
}

/// The value of `-C`/`--directory` among `flags`, in any of its spellings.
fn dir_flag(flags: &[String]) -> Option<&str> {
    let mut it = flags.iter().map(String::as_str);
    let mut found = None;
    while let Some(a) = it.next() {
        if a == "-C" || a == "--directory" {
            found = it.next();
        } else if let Some(v) =
            a.strip_prefix("--directory=").or_else(|| a.strip_prefix("-C").filter(|v| !v.is_empty()))
        {
            found = Some(v);
        }
    }
    found
}

/// A task named like a built-in command (`run`, `log`, `watch`...) wins, so
/// `giant <task>` always means the task. `--builtin` gets the command back.
fn shadow_builtins(mut argv: Vec<String>) -> Vec<String> {
    if argv.iter().any(|a| a == "--builtin") {
        return argv;
    }
    let Some(i) = first_word(&argv) else { return argv };
    if !builtins().contains(&argv[i]) {
        return argv;
    }
    let dir = dir_flag(&argv[..i]).map(PathBuf::from).or_else(|| std::env::current_dir().ok());
    if dir.is_some_and(|d| is_task_name(&d, &argv[i])) {
        argv.insert(i, "run".into());
    }
    argv
}

pub fn main() -> Result<i32> {
    let cli = Cli::parse_from(shadow_builtins(std::env::args().collect()));
    // Before resolving the working directory: these work outside a workspace,
    // and the server's directory may not exist yet.
    match &cli.cmd {
        Some(Cmd::Cache { cmd: CacheCmd::Serve { addr, dir, token, read_token } }) => {
            let dir = dir.clone().unwrap_or_else(crate::cache::Store::default_dir);
            let tokens = crate::serve::Tokens { write: token.clone(), read: read_token.clone() };
            crate::serve::serve(addr, dir, tokens)?;
            return Ok(0);
        }
        Some(Cmd::Cache { cmd: CacheCmd::Gc { max_size, max_age, dir: Some(dir) } }) => {
            return gc(&crate::cache::Store::open(dir.clone(), None, false), *max_size, *max_age);
        }
        _ => {}
    }
    let cwd = match &cli.dir {
        Some(d) => std::fs::canonicalize(d).with_context(|| format!("no such directory {}", d.display()))?,
        None => std::env::current_dir()?,
    };
    crate::signals::install();
    match &cli.cmd {
        Some(Cmd::Init { names, check }) => return crate::init::run(&cwd, names, *check),
        Some(Cmd::Completions { shell }) => {
            print!("{}", crate::complete::script(shell)?);
            return Ok(0);
        }
        Some(Cmd::Complete) => {
            complete(&cwd);
            return Ok(0);
        }
        Some(Cmd::Watch { tasks }) => return watch(&cli, &cwd, tasks),
        // go can run outside a workspace too; then it's the default cache and
        // GIANT_REMOTE_CACHE.
        Some(Cmd::Cache { cmd: CacheCmd::Gocacheprog }) => {
            let store = Workspace::discover(&cwd).map(|ws| ws.store()).unwrap_or_else(|_| {
                let remote = std::env::var("GIANT_REMOTE_CACHE").ok().filter(|r| !r.is_empty());
                std::sync::Arc::new(crate::cache::Store::open(crate::cache::Store::default_dir(), remote, true))
            });
            return crate::gocache::serve(store);
        }
        _ => {}
    }
    let ws = Workspace::discover(&cwd)?;
    let ctx = ws.context_package(&cwd)?;
    match &cli.cmd {
        None => list(&ws, &ctx, false),
        Some(Cmd::List { all }) => list(&ws, &ctx, *all),
        Some(Cmd::Run { tasks } | Cmd::External(tasks)) => match (package_only(&ws, &ctx, tasks)?, tasks.as_slice()) {
            (Some(pkg), _) => list(&ws, &pkg, false),
            (None, [task, flag]) if flag == "--help" || flag == "-h" => task_help(&ws, &ctx, task),
            (None, _) => execute(&cli, &ws, &parse_requests(&ws, &ctx, tasks)?),
        },
        Some(Cmd::Why { task }) => why(&ws, &ctx, task),
        Some(Cmd::Log { task }) => log(&ws, &ctx, task),
        Some(Cmd::Query { expr }) => {
            for l in query::eval(&ws, &ctx, expr)? {
                println!("{l}");
            }
            Ok(0)
        }
        Some(Cmd::Graph { tasks, format }) => {
            print!("{}", query::graph(&ws, &ctx, tasks, format)?);
            Ok(0)
        }
        Some(Cmd::Affected { since, run: do_run, names }) => {
            let labels = query::affected(&ws, since, names)?;
            if *do_run {
                if labels.is_empty() {
                    eprintln!("nothing affected since {since}");
                    return Ok(0);
                }
                let requests: Vec<_> = labels.into_iter().map(|l| (l, Vec::new())).collect();
                execute(&cli, &ws, &[requests])
            } else {
                for l in labels {
                    println!("{l}");
                }
                Ok(0)
            }
        }
        Some(Cmd::Cache { cmd }) => cache_cmd(&ws, cmd),
        Some(Cmd::Init { .. } | Cmd::Watch { .. } | Cmd::Completions { .. } | Cmd::Complete) => {
            unreachable!("handled above")
        }
    }
}

/// `giant //svc/api`: a package without a task name lists that package's tasks.
fn package_only(ws: &Workspace, ctx: &RelPath, words: &[String]) -> Result<Option<RelPath>> {
    let [word] = words else { return Ok(None) };
    match label::parse_ref(word, ctx) {
        Ok(TaskRef::Exact { pkg, name: None }) if ws.package(&pkg)?.is_some() => Ok(Some(pkg)),
        _ => Ok(None),
    }
}

/// Split command-line words into task requests. A task that declares `args`
/// takes as many words as it accepts; one that doesn't is followed by more
/// task names, or takes the remaining words as positional arguments if the
/// next word isn't a task. `--` ends the task list.
fn parse_requests(ws: &Workspace, ctx: &RelPath, words: &[String]) -> Result<Vec<Vec<Request>>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        i += 1;
        if w == "--" {
            bail!("`--` must follow a task name");
        }
        let labels = resolve(ws, ctx, w)?;
        let task = ws.task(&labels[0])?;
        let params = args::parse_spec(&task.args).with_context(|| format!("in {}", labels[0]))?;
        let rest = &words[i..];
        let taken: Vec<String> = if rest.first().is_some_and(|w| w == "--") {
            i = words.len();
            rest[1..].to_vec()
        } else if !params.is_empty() {
            let n = args::takes(&params, rest.len());
            i += n;
            rest[..n].to_vec()
        } else if rest.first().is_some_and(|next| is_task(ws, ctx, next)) {
            Vec::new()
        } else {
            i = words.len();
            rest.to_vec()
        };
        out.push(labels.into_iter().map(|l| (l, taken.clone())).collect());
    }
    Ok(out)
}

fn resolve(ws: &Workspace, ctx: &RelPath, word: &str) -> Result<Vec<Label>> {
    ws.resolve(&label::parse_ref(word, ctx)?, ctx, None, true)
}

fn is_task(ws: &Workspace, ctx: &RelPath, word: &str) -> bool {
    resolve(ws, ctx, word).is_ok()
}

fn prepare(ws: &Workspace, requests: &[Vec<Request>]) -> Result<(Plan, Vec<Job>)> {
    let plan = Plan::build(ws, requests)?;
    let jobs = plan.nodes.iter().map(|n| Job::from_node(ws, n)).collect::<Result<Vec<_>>>()?;
    Ok((plan, jobs))
}

fn execute(cli: &Cli, ws: &Workspace, requests: &[Vec<Request>]) -> Result<i32> {
    let (plan, jobs) = prepare(ws, requests)?;
    execute_plan(cli, ws, &plan, jobs)
}

fn execute_plan(cli: &Cli, ws: &Workspace, plan: &Plan, mut jobs: Vec<Job>) -> Result<i32> {
    if cli.dry_run {
        let style = Style::detect();
        for (j, decided) in jobs.iter().zip(reruns(ws, plan, &jobs)?) {
            let kind = match decided {
                Some((_, rerun)) if rerun || cli.force || cli.verify => " (will run)".to_string(),
                Some(_) => style.cyan(" (cache hit)"),
                None => String::new(),
            };
            println!("{}{kind}", style.bold(&j.label.short()));
            for s in &j.steps {
                println!("  {}", style.dim(&format!("$ {s}")));
            }
        }
        return Ok(0);
    }
    if !cli.yes {
        for (label, q) in jobs.iter().filter_map(|j| Some((&j.label, j.confirm.as_deref()?))) {
            if !confirm(q).with_context(|| format!("{} asks `{q}`", label.short()))? {
                bail!("cancelled");
            }
        }
    }

    let verbosity = match (cli.quiet, cli.verbose) {
        (true, _) => Verbosity::Quiet,
        (_, true) => Verbosity::Verbose,
        _ => Verbosity::Normal,
    };
    let runnable = jobs.iter().filter(|j| !j.steps.is_empty()).count();
    // Stopped when it goes out of scope, at the end of the run.
    let sccache = (runnable > 0).then(|| crate::sccache::start(ws)).flatten();
    if let Some(s) = &sccache {
        jobs.iter_mut().for_each(|j| j.tool_env.extend(s.env.clone()));
    }
    let width = jobs.iter().map(|j| j.label.short().len()).max().unwrap_or(0);
    let sinks: Vec<&String> = ws.settings.events.sinks.iter().chain(&cli.events).collect();
    let stdout_taken = sinks.iter().any(|s| *s == "-");
    let bus = Bus::default();
    // CI logs keep every line, so they get all of it as it comes.
    let stream = cli.stream || std::env::var_os("CI").is_some();
    bus.add(Box::new(ui::Terminal::new(verbosity, runnable, width, stream, !cli.no_progress, stdout_taken)));
    for spec in sinks {
        bus.add(events::open_sink(spec, &ws.root)?);
    }

    let opts = exec::Options {
        jobs: cli
            .jobs
            .or(ws.settings.jobs)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())),
        keep_going: cli.keep_going,
        stdout_taken,
    };
    let ctx = exec::Ctx {
        store: ws.store(),
        hasher: ws.hasher(),
        bus: bus.clone(),
        state_dir: ws.state_dir(),
        force: cli.force,
        verify: cli.verify,
        jobserver: jobserver::Client::new(opts.jobs.max(1)).context("creating the jobserver")?,
    };
    let code = exec::run(plan, jobs, ctx, &opts);
    bus.finish();
    Ok(code)
}

/// Tasks visible from `cwd` (this package, then the root), then built-in
/// commands. Errors are swallowed: a broken config just completes less.
fn complete(cwd: &Path) {
    fn first_line(s: &str) -> &str {
        s.lines().next().unwrap_or_default()
    }
    let mut seen = std::collections::HashSet::new();
    if let Ok(ws) = Workspace::discover(cwd) {
        let ctx = ws.context_package(cwd).unwrap_or_default();
        for pkg in ws.lookup_packages(&ctx).unwrap_or_default() {
            let fresh = pkg.listed().filter(|(n, _)| seen.insert(n.to_string()));
            for (name, t) in fresh {
                println!("{name}\t{}", first_line(t.description.as_deref().unwrap_or("task")));
            }
        }
    }
    for c in Cli::command().get_subcommands().filter(|c| !c.is_hide_set() && !seen.contains(c.get_name())) {
        let about = c.get_about().map(ToString::to_string).unwrap_or_default();
        println!("{}\t{}", c.get_name(), first_line(&about));
    }
}

/// Run, then rerun on every change, until interrupted. The workspace is
/// reloaded each round so config edits apply; a broken config is reported and
/// waited out.
fn watch(cli: &Cli, cwd: &Path, words: &[String]) -> Result<i32> {
    let style = Style::detect();
    let mut root = crate::watch::fallback_root(cwd);
    let mut watched = crate::watch::watched(&[]);
    loop {
        let mut before_inputs = None;
        let mut round = || -> Result<()> {
            let ws = Workspace::discover(cwd)?;
            let ctx = ws.context_package(cwd)?;
            let (plan, jobs) = prepare(&ws, &parse_requests(&ws, &ctx, words)?)?;
            (root, watched) = (ws.root.clone(), crate::watch::watched(&jobs));
            before_inputs = crate::watch::snapshot(&root, &watched.inputs).ok();
            execute_plan(cli, &ws, &plan, jobs)?;
            Ok(())
        };
        if let Err(e) = round() {
            eprintln!("{} {e:#}", style.red("error:"));
        }
        if crate::signals::interrupted() {
            return Ok(130);
        }
        eprintln!("{}", style.dim("watching for changes (ctrl-c to stop)"));
        let after = crate::watch::snapshots(&root, &watched);
        let before = after.map(|(inputs, owned)| (before_inputs.unwrap_or(inputs), owned));
        if !crate::watch::wait_for_change(&root, &watched, before) {
            return Ok(130);
        }
    }
}

fn list(ws: &Workspace, ctx: &RelPath, all: bool) -> Result<i32> {
    let style = Style::detect();
    let pkgs = if all { ws.all_packages()? } else { ws.lookup_packages(ctx)? };
    let rules = ws.rules();
    let mut first = true;
    for pkg in pkgs {
        let tasks: Vec<_> = pkg.listed().collect();
        if tasks.is_empty() {
            continue;
        }
        if !first {
            println!();
        }
        first = false;
        if all || !ctx.is_empty() {
            println!("{}", style.bold(&format!("//{}", pkg.rel)));
        }
        let rows: Vec<(String, String)> = tasks
            .iter()
            .map(|(name, t)| {
                let params = args::parse_spec(&t.args).map(|p| args::usage(&p)).unwrap_or_default();
                let head = if params.is_empty() { name.to_string() } else { format!("{name} {params}") };
                // Without a description, show what it does: the rule, command or deps.
                let mut desc = match (&t.description, &t.rule, &t.run) {
                    (Some(d), _, _) => d.lines().next().unwrap_or_default().to_string(),
                    (None, Some(rule), _) => {
                        style.dim(&rules.last_description(&Label::new(pkg.rel.clone(), *name)).unwrap_or(rule.clone()))
                    }
                    (None, None, Some(run)) => {
                        let cmd = run.steps().first().map(ToString::to_string).unwrap_or_default();
                        let line = cmd.lines().next().unwrap_or_default();
                        style.dim(&line.chars().take(60).collect::<String>())
                    }
                    (None, None, None) => style.dim(&format!("→ {}", t.deps.join(" "))),
                };
                if !t.aliases.is_empty() {
                    desc = format!("{desc} {}", style.dim(&format!("[{}]", t.aliases.join(", "))));
                }
                if (t.inputs.is_some() || t.rule.is_some()) && t.cache != Some(false) {
                    desc = format!("{desc} {}", style.cyan("◆"));
                }
                (head, desc.trim().to_string())
            })
            .collect();
        let w = rows.iter().map(|(h, _)| h.len()).max().unwrap_or(0);
        for (h, d) in rows {
            println!("  {h:<w$}  {d}");
        }
    }
    if first {
        println!(
            "no tasks yet; add one to {}:\n\n  [task]\n  hello = \"echo hello\"",
            ws.root.join(crate::config::FILE_NAME).display()
        );
    }
    let names = builtins();
    let shadowed = ws.lookup_packages(ctx)?.iter().find_map(|p| p.tasks.keys().find(|t| names.contains(t)).cloned());
    if let Some(t) = shadowed {
        let note = format!("note: `giant {t}` runs your task; `giant --builtin {t}` runs the built-in command");
        println!("\n{}", style.dim(&note));
    }
    // For people, left out when piped (`giant list | fzf`): where the other
    // packages' tasks are, and a hint.
    let tty = std::io::IsTerminal::is_terminal(&std::io::stdout());
    if tty && !all {
        const SHOWN: usize = 12;
        // Extra, so a broken config elsewhere is only a warning here.
        let all = ws.all_packages().unwrap_or_else(|e| {
            eprintln!("giant: warning: {e:#}");
            Vec::new()
        });
        let others: Vec<(String, String)> = all
            .iter()
            .filter(|p| p.rel != *ctx && !p.rel.is_root())
            .map(|p| {
                let names: Vec<&str> = p.listed().map(|(n, _)| n.as_str()).collect();
                (format!("//{}", p.rel), names.join(" "))
            })
            .filter(|(_, names)| !names.is_empty())
            .collect();
        if !others.is_empty() {
            println!("\n{}", style.bold("Other packages"));
            let w = others.iter().take(SHOWN).map(|(p, _)| p.len()).max().unwrap_or(0);
            for (p, names) in others.iter().take(SHOWN) {
                println!("  {p:<w$}  {}", style.dim(names));
            }
            if others.len() > SHOWN {
                println!("  {}", style.dim(&format!("and {} more", others.len() - SHOWN)));
            }
        }
    }
    if !first && tty {
        let more = if all { "" } else { " · giant list --all" };
        let hint = format!("◆ cached · giant <task> [args] to run · giant <task> --help{more}");
        println!("\n{}", style.dim(&hint));
    }
    Ok(0)
}

fn resolve_one(ws: &Workspace, ctx: &RelPath, task: &str) -> Result<Label> {
    let labels = resolve(ws, ctx, task)?;
    match labels.as_slice() {
        [l] => Ok(l.clone()),
        _ => bail!("`{task}` matches {} tasks; name one", labels.len()),
    }
}

fn why(ws: &Workspace, ctx: &RelPath, task: &str) -> Result<i32> {
    let label = resolve_one(ws, ctx, task)?;
    let plan = Plan::build(ws, &[vec![(label, Vec::new())]])?;
    let jobs = plan.nodes.iter().map(|n| Job::from_node(ws, n)).collect::<Result<Vec<_>>>()?;
    let decided = reruns(ws, &plan, &jobs)?;
    let style = Style::detect();
    for (i, node) in plan.nodes.iter().enumerate() {
        let name = style.bold(&node.label.short());
        let Some((parts, rerun)) = &decided[i] else {
            if !jobs[i].steps.is_empty() {
                println!("{name}: always runs (no `inputs` declared)");
            }
            continue;
        };
        if !rerun {
            println!("{name}: {}", style.green("cache hit"));
            continue;
        }
        let dep_reruns: Vec<String> = node
            .deps
            .iter()
            .filter(|&&d| matches!(decided[d], Some((_, true))))
            .map(|&d| plan.nodes[d].label.short())
            .collect();
        let mut reasons = match LastRun::load(&ws.state_dir(), &node.label) {
            None => vec!["no previous run".to_string()],
            Some(last) => parts.diff(&last.parts),
        };
        reasons.extend(dep_reruns.iter().map(|d| format!("dependency {d} will rerun; its outputs may change")));
        if reasons.is_empty() {
            reasons.push("inputs unchanged, but the cache entry is gone".into());
        }
        println!("{name}: {}", style.red("will run"));
        for r in reasons {
            println!("  - {r}");
        }
    }
    Ok(0)
}

/// For each cached task in the plan, its key parts and whether it would run;
/// `None` for tasks without a cache. Nodes come in dependency order, so a
/// node's deps are decided before it.
fn reruns(ws: &Workspace, plan: &Plan, jobs: &[Job]) -> Result<Vec<Option<(KeyParts, bool)>>> {
    let (hasher, store) = (ws.hasher(), ws.store());
    let mut out: Vec<Option<(KeyParts, bool)>> = Vec::with_capacity(jobs.len());
    for (node, job) in plan.nodes.iter().zip(jobs) {
        if job.cache.is_none() {
            out.push(None);
            continue;
        }
        let deps = node
            .deps
            .iter()
            .filter_map(|&d| {
                let l = &plan.nodes[d].label;
                LastRun::load(&ws.state_dir(), l).map(|r| (l.short(), r.output_digest))
            })
            .collect();
        let parts = job.key_parts(&hasher, deps)?;
        let dep_reruns = node.deps.iter().any(|&d| matches!(out[d], Some((_, true))));
        let rerun = dep_reruns || store.get_action(&parts.key()).is_none();
        out.push(Some((parts, rerun)));
    }
    Ok(out)
}

fn log(ws: &Workspace, ctx: &RelPath, task: &str) -> Result<i32> {
    let label = resolve_one(ws, ctx, task)?;
    let bytes = match std::fs::read(crate::job::log_path(&ws.state_dir(), &label)) {
        Ok(bytes) => bytes,
        Err(_) => {
            let last =
                LastRun::load(&ws.state_dir(), &label).with_context(|| format!("{label} has no recorded run"))?;
            last.log.map(|hash| ws.store().read_blob(&hash)).transpose()?.unwrap_or_default()
        }
    };
    if bytes.is_empty() {
        eprintln!("{label} printed nothing");
    }
    let colored = Style::detect().color
        && (std::env::var_os("CLICOLOR_FORCE").is_some() || std::io::IsTerminal::is_terminal(&std::io::stdout()));
    if colored {
        std::io::Write::write_all(&mut std::io::stdout(), &bytes)?;
    } else {
        print!("{}", ui::strip_colors(&String::from_utf8_lossy(&bytes)));
    }
    Ok(0)
}

fn cache_cmd(ws: &Workspace, cmd: &CacheCmd) -> Result<i32> {
    let store = ws.store();
    match cmd {
        CacheCmd::Dir => println!("{}", store.dir().display()),
        CacheCmd::Serve { .. } | CacheCmd::Gocacheprog => unreachable!("handled before workspace discovery"),
        CacheCmd::Stats => {
            let (actions, blobs, bytes) = store.stats();
            println!("{}\n  {actions} actions, {blobs} blobs, {:.1} MiB", store.dir().display(), mib(bytes));
        }
        CacheCmd::Clean => {
            let freed = store.clean()?;
            let _ = std::fs::remove_dir_all(ws.state_dir().join("runs"));
            let _ = std::fs::remove_dir_all(ws.state_dir().join("logs"));
            println!("freed {:.1} MiB", mib(freed));
        }
        CacheCmd::Gc { max_size, max_age, .. } => return gc(&store, *max_size, *max_age),
    }
    Ok(0)
}

fn gc(store: &crate::cache::Store, max_size: Option<u64>, max_age: std::time::Duration) -> Result<i32> {
    let s = store.gc(max_size, Some(max_age))?;
    println!("removed {} actions and {} blobs, freed {:.1} MiB", s.actions, s.blobs, mib(s.freed));
    Ok(0)
}

fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len()));
    let n: f64 = num.parse().map_err(|_| format!("bad size `{s}`"))?;
    let mult = match unit.to_ascii_uppercase().trim_end_matches('B').trim_end_matches('I') {
        "" => 1u64,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "T" => 1 << 40,
        _ => return Err(format!("bad size unit in `{s}` (use K, M, G or T)")),
    };
    Ok((n * mult as f64) as u64)
}

fn parse_age(s: &str) -> Result<std::time::Duration, String> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.len().saturating_sub(1));
    let n: u64 = num.parse().map_err(|_| format!("bad duration `{s}` (e.g. 30d, 12h)"))?;
    let secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 7 * 86400,
        _ => return Err(format!("bad duration unit in `{s}` (use s, m, h, d or w)")),
    };
    Ok(std::time::Duration::from_secs(n * secs))
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// `giant deploy --help`: what a task is for, how to call it and what it runs.
/// `giant deploy -- --help` passes `--help` to the command instead.
fn task_help(ws: &Workspace, ctx: &RelPath, word: &str) -> Result<i32> {
    let label = resolve_one(ws, ctx, word)?;
    let t = ws.task(&label)?;
    let style = Style::detect();
    let usage = args::usage(&args::parse_spec(&t.args)?);
    println!("{}", style.bold(format!("giant {} {usage}", label.short()).trim_end()));
    if let Some(d) = &t.description {
        println!("\n{}", d.trim_end());
    }
    println!();
    let row = |k: &str, v: &str| println!("  {}  {v}", style.dim(&format!("{k:<7}")));
    for (i, step) in t.run.iter().flat_map(|r| r.steps()).enumerate() {
        row(if i == 0 { "runs" } else { "" }, &step.to_string());
    }
    for (name, allowed) in &t.choices {
        row("choices", &format!("{name}: {}", allowed.join(", ")));
    }
    if let Some(q) = &t.confirm {
        row("asks", q);
    }
    if !t.deps.is_empty() {
        row("deps", &t.deps.join(" "));
    }
    let cached = match (&t.inputs, t.outputs.is_empty()) {
        _ if t.cache == Some(false) => "no, it has `cache = false`".to_string(),
        (None, _) => "no, it has no inputs".to_string(),
        (Some(_), true) => "yes".to_string(),
        (Some(_), false) => format!("yes, restoring {}", t.outputs.join(" ")),
    };
    row("cached", &cached);
    row("package", &format!("//{}", label.pkg));
    Ok(0)
}

/// Ask on the terminal. Without one (CI, agents) there's nobody to answer, so
/// fail instead of hanging; `--yes` answers for them.
fn confirm(question: &str) -> Result<bool> {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        bail!("no terminal to answer on; pass --yes to confirm");
    }
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn finds_first_word() {
        assert_eq!(first_word(&argv("giant -j 4 -f build")), Some(4));
        assert_eq!(first_word(&argv("giant --events - -C x build")), Some(5));
        assert_eq!(first_word(&argv("giant -f")), None);
        assert_eq!(first_word(&argv("giant -- build")), None);
    }

    #[test]
    fn sizes_and_ages() {
        assert_eq!(parse_size("10G"), Ok(10 << 30));
        assert_eq!(parse_size("1.5MiB"), Ok(3 << 19));
        assert_eq!(parse_size("512"), Ok(512));
        assert!(parse_size("5X").is_err());
        assert_eq!(parse_age("2d"), Ok(std::time::Duration::from_secs(2 * 86400)));
        assert!(parse_age("2y").is_err());
    }

    #[test]
    fn dir_flag_spellings() {
        assert_eq!(dir_flag(&argv("giant -C a")), Some("a"));
        assert_eq!(dir_flag(&argv("giant --directory=b")), Some("b"));
        assert_eq!(dir_flag(&argv("giant -Cc -f")), Some("c"));
        assert_eq!(dir_flag(&argv("giant -f")), None);
    }
}
