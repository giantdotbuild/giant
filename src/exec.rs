//! The parallel scheduler and task execution, including cache lookups.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::cache::{self, ActionResult, OutputFile, Store};
use crate::config::Step;
use crate::events::{Bus, Event, Status};
use crate::files::{self, Globs, Hasher};
use crate::job::{Job, LastRun};
use crate::plan::Plan;
use crate::relpath::RelPath;
use crate::signals::{self, interrupted};

#[derive(Debug, Clone)]
pub struct Options {
    pub jobs: usize,
    /// Keep starting independent tasks after a failure.
    pub keep_going: bool,
    /// Events go to stdout, so no task gets the terminal's stdout.
    pub stdout_taken: bool,
}

/// Shared services a run needs.
#[derive(Clone)]
pub struct Ctx {
    pub store: Arc<Store>,
    pub hasher: Arc<Hasher>,
    pub bus: Bus,
    pub state_dir: PathBuf,
    /// Ignore cache hits and run everything.
    pub force: bool,
    /// Shared with the tools tasks run (`make`, `cargo`), holding `-j` tokens.
    pub jobserver: jobserver::Client,
}

#[derive(Clone, Copy, PartialEq)]
enum Io {
    /// Terminal attached directly: interactive, colors, no capture.
    Inherit,
    Pipe,
}

struct Outcome {
    status: Status,
    /// Output digest, for cacheable tasks.
    digest: Option<String>,
}

enum Msg {
    /// A task finished; a failure carries its exit code.
    Done(usize, Result<Outcome, Option<i32>>),
    Token(jobserver::Acquired),
}

enum State {
    Pending,
    Running,
    Done { ok: bool, digest: Option<String> },
}

/// Run the plan. Returns the process exit code: 0, or the first failing
/// task's exit code.
pub fn run(plan: &Plan, jobs: Vec<Job>, ctx: Ctx, opts: &Options) -> i32 {
    let started = Instant::now();
    let bus = ctx.bus.clone();
    let n = plan.nodes.len();
    let single = jobs.iter().filter(|j| !j.steps.is_empty()).count() <= 1;
    bus.emit(Event::BuildStarted { version: crate::events::SCHEMA_VERSION, tasks: n, jobs: opts.jobs });

    let mut state: Vec<State> = (0..n).map(|_| State::Pending).collect();
    let mut jobs: Vec<Option<Job>> = jobs.into_iter().map(Some).collect();
    let (tx, rx) = mpsc::channel::<Msg>();
    // Every running task holds tokens from the jobserver its tools share, so
    // nested `make`/`cargo` parallelism stays within `-j` too.
    let token_tx = tx.clone();
    let helper = match ctx.jobserver.clone().into_helper_thread(move |t| {
        if let Ok(t) = t {
            let _ = token_tx.send(Msg::Token(t));
        }
    }) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("error: starting the jobserver: {e}");
            return 2;
        }
    };
    let mut tokens = Vec::new();
    let mut requested = 0usize;
    let mut running = 0usize;
    let mut interactive_running = false;
    let mut aborted = false;
    let (mut ran, mut cached, mut failed) = (0, 0, 0);
    let mut exit_code = 0;

    loop {
        let mut waiting = false;
        if !interrupted() && (!aborted || opts.keep_going) {
            for i in 0..n {
                if interactive_running {
                    break;
                }
                if !matches!(state[i], State::Pending) {
                    continue;
                }
                let node = &plan.nodes[i];
                if !node.deps.iter().chain(&node.after).all(|&d| matches!(state[d], State::Done { ok: true, .. })) {
                    continue;
                }
                let job = jobs[i].take().expect("each job is started once");
                if job.interactive && running > 0 {
                    jobs[i] = Some(job);
                    break;
                }
                let need = if job.steps.is_empty() { 0 } else { job.cpus.min(opts.jobs.max(1)) };
                // Once a task waits for tokens, later tasks can't take them
                // (it would starve), but ones needing none still start.
                if waiting && need > 0 {
                    jobs[i] = Some(job);
                    continue;
                }
                if tokens.len() < need {
                    let missing = need - tokens.len();
                    for _ in requested..missing {
                        helper.request_token();
                    }
                    requested = requested.max(missing);
                    jobs[i] = Some(job);
                    waiting = true;
                    continue;
                }
                let held: Vec<_> = tokens.drain(..need).collect();
                let deps: BTreeMap<String, String> = node
                    .deps
                    .iter()
                    .filter_map(|&d| match &state[d] {
                        State::Done { digest: Some(dg), .. } => Some((plan.nodes[d].label.short(), dg.clone())),
                        _ => None,
                    })
                    .collect();
                let attach = job.interactive || (single && job.cache.is_none() && !opts.stdout_taken);
                let io = if attach { Io::Inherit } else { Io::Pipe };
                interactive_running = job.interactive;
                state[i] = State::Running;
                running += 1;
                let (tx, ctx) = (tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let r = execute(&ctx, &job, deps, io);
                    drop(held);
                    let _ = tx.send(Msg::Done(i, r));
                });
            }
        }
        if !waiting {
            // Hand back tokens nobody is waiting for, so tools can use them.
            tokens.clear();
            if running == 0 {
                break;
            }
        }
        let msg = loop {
            match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(msg) => break msg,
                Err(mpsc::RecvTimeoutError::Timeout) => bus.tick(),
                Err(mpsc::RecvTimeoutError::Disconnected) => unreachable!("workers hold a sender"),
            }
        };
        let (i, result) = match msg {
            Msg::Token(t) => {
                requested = requested.saturating_sub(1);
                tokens.push(t);
                continue;
            }
            Msg::Done(i, result) => (i, result),
        };
        running -= 1;
        interactive_running = false;
        match result {
            Ok(o) => {
                match o.status {
                    Status::Cached | Status::Fresh | Status::Exists => cached += 1,
                    _ if plan.nodes[i].task.run.is_some() => ran += 1,
                    _ => {}
                }
                state[i] = State::Done { ok: true, digest: o.digest };
            }
            Err(code) => {
                failed += 1;
                if exit_code == 0 {
                    exit_code = code.filter(|c| *c != 0).unwrap_or(1);
                }
                aborted = true;
                state[i] = State::Done { ok: false, digest: None };
            }
        }
    }

    let mut skipped = 0;
    for (i, s) in state.iter().enumerate() {
        if matches!(s, State::Pending) {
            skipped += 1;
            bus.emit(Event::TaskFinished {
                task: plan.nodes[i].label.to_string(),
                status: Status::Skipped,
                exit_code: None,
                duration_ms: 0,
                error: None,
            });
        }
    }
    let ok = failed == 0 && skipped == 0;
    bus.emit(Event::BuildFinished {
        ok,
        duration_ms: started.elapsed().as_millis() as u64,
        ran,
        cached,
        failed,
        skipped,
    });
    if let Err(e) = ctx.hasher.save() {
        eprintln!("giant: warning: saving stat cache: {e:#}");
    }
    if interrupted() {
        130
    } else if ok {
        0
    } else {
        exit_code.max(1)
    }
}

fn execute(ctx: &Ctx, job: &Job, deps: BTreeMap<String, String>, io: Io) -> Result<Outcome, Option<i32>> {
    let task = job.label.to_string();
    let start = Instant::now();
    if job.steps.is_empty() {
        // A pure grouping task: nothing to run, nothing to report.
        return Ok(Outcome { status: Status::Ok, digest: None });
    }
    let attached = matches!(io, Io::Inherit);
    ctx.bus.emit(Event::TaskStarted { task: task.clone(), cacheable: job.cache.is_some(), attached });
    let log = Mutex::new(Vec::new());
    let result = if job.cache.is_some() {
        execute_cached(ctx, job, deps, io, &log)
    } else {
        run_steps(ctx, job, io, Some(&log), None).map(|()| (Status::Ok, None))
    };
    // Keep the output of a run that got to its commands; after a cache hit, or a
    // run on the terminal, an older one would be stale. Best effort: a log that
    // can't be kept mustn't fail the task.
    let ran = matches!(result, Ok((Status::Ok, _))) || result.as_ref().is_err_and(|e| e.is::<StepFailed>());
    let hit = matches!(result, Ok((Status::Cached | Status::Fresh | Status::Exists, _)));
    let path = crate::job::log_path(&ctx.state_dir, &job.label);
    if ran && !attached {
        let _ = files::write_atomic(&path, &log.into_inner().unwrap());
    } else if ran || hit {
        let _ = std::fs::remove_file(&path);
    }
    let duration_ms = start.elapsed().as_millis() as u64;
    match result {
        Ok((status, digest)) => {
            ctx.bus.emit(Event::TaskFinished { task, status, exit_code: Some(0), duration_ms, error: None });
            Ok(Outcome { status, digest })
        }
        Err(e) => {
            let (exit_code, error) = match e.downcast_ref::<StepFailed>() {
                Some(sf) => (sf.0, None),
                None => (None, Some(format!("{e:#}"))),
            };
            ctx.bus.emit(Event::TaskFinished { task, status: Status::Failed, exit_code, duration_ms, error });
            Err(exit_code)
        }
    }
}

/// Tag for "the command exited non-zero", as opposed to an internal error.
#[derive(Debug)]
struct StepFailed(Option<i32>);
impl std::fmt::Display for StepFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(c) => write!(f, "exited with code {c}"),
            None => write!(f, "killed by a signal"),
        }
    }
}
impl std::error::Error for StepFailed {}

fn execute_cached(
    ctx: &Ctx,
    job: &Job,
    deps: BTreeMap<String, String>,
    io: Io,
    log: &Mutex<Vec<u8>>,
) -> Result<(Status, Option<String>)> {
    let task = job.label.to_string();
    let spec = job.cache.as_ref().expect("checked by caller");
    let parts = job.key_parts(&ctx.hasher, deps)?;
    let key = parts.key();
    let last = LastRun::load(&ctx.state_dir, &job.label);

    if !ctx.force {
        let read = last.as_ref().and_then(|l| l.read.clone());
        let hit = ctx.store.get_action(&key).map(|r| (r, false)).or_else(|| {
            let narrowed = parts.narrowed(read.as_ref()?).key();
            ctx.store.get_action(&narrowed).map(|r| (r, true))
        });
        if let Some((result, narrowed)) = hit {
            let restored = restore(ctx, job, &spec.outputs, &result)?;
            ctx.bus.emit(Event::CacheHit { task: task.clone(), key: key.clone(), restored, narrowed });
            let digest = result.output_digest();
            let unchanged = last.as_ref().is_some_and(|l| l.key == key && l.output_digest == digest);
            if !unchanged {
                LastRun { label: task, key, output_digest: digest.clone(), parts, read, log: result.log.clone() }
                    .save(&ctx.state_dir, &job.label)?;
            }
            let fresh = restored == 0 && last.is_some_and(|l| l.output_digest == digest);
            return Ok((if fresh { Status::Fresh } else { Status::Cached }, Some(digest)));
        }
    }

    let reasons = match (&last, ctx.force) {
        (_, true) => vec!["forced".to_string()],
        (None, false) => vec!["no previous run".to_string()],
        (Some(l), false) => {
            let d = parts.diff(&l.parts);
            if d.is_empty() { vec!["not in cache".to_string()] } else { d }
        }
    };
    ctx.bus.emit(Event::CacheMiss { task: task.clone(), key: key.clone(), reasons });

    // Found elsewhere counts as a run that produced nothing, so it's stored like one.
    let found = match &spec.exists {
        Some(check) if !ctx.force => exists(job, check, &key)?,
        _ => false,
    };
    let start = Instant::now();
    if !found {
        run_steps(ctx, job, io, Some(log), Some(&key))?;
    }
    let duration_ms = start.elapsed().as_millis() as u64;

    let outputs = collect_outputs(&ctx.store, &job.root, &spec.outputs)?;
    let log_bytes = log.lock().unwrap();
    let log_hash = if log_bytes.is_empty() { None } else { Some(ctx.store.put_bytes(&log_bytes)?) };
    let result = ActionResult { outputs, log: log_hash.clone(), duration_ms };
    ctx.store.put_action(&key, &result)?;

    let read = match &spec.depfile {
        Some(df) => {
            let read = read_depfile(&job.root, &job.cwd, df, &parts.files)?;
            ctx.store.put_action(&parts.narrowed(&read).key(), &result)?;
            Some(read)
        }
        None => None,
    };
    let digest = result.output_digest();
    LastRun { label: task, key, output_digest: digest.clone(), parts, read, log: log_hash }
        .save(&ctx.state_dir, &job.label)?;
    Ok((if found { Status::Exists } else { Status::Ok }, Some(digest)))
}

/// The inputs whose contents count after a dep file: the files it lists, and
/// every input of a kind it doesn't list. A Rust `.d` names `.rs` files, so
/// `Cargo.toml` and `.cargo/config.toml` always count. A dep file may narrow
/// the inputs, never extend them.
fn read_depfile(
    root: &Path,
    cwd: &RelPath,
    depfile: &str,
    inputs: &BTreeMap<RelPath, String>,
) -> Result<BTreeSet<RelPath>> {
    let path = root.join(depfile);
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading dep file {}", path.display()))?;
    let mut read = BTreeSet::new();
    for dep in files::parse_depfile(&text)? {
        let p = Path::new(&dep);
        let rel = if p.is_absolute() { RelPath::under(root, p) } else { cwd.join(&dep) };
        let Ok(rel) = rel else { continue };
        if inputs.contains_key(&rel) {
            read.insert(rel);
        }
    }
    let ext = |p: &str| Path::new(p).extension().map(|e| e.to_owned());
    let listed: BTreeSet<_> = read.iter().map(|p| ext(p)).collect();
    read.extend(inputs.keys().filter(|p| !listed.contains(&ext(p))).cloned());
    Ok(read)
}

/// Make the outputs match a cached result: restore missing or changed files,
/// and remove files under the output patterns that the result doesn't have
/// (left over from an earlier run). Returns how many files changed.
fn restore(ctx: &Ctx, job: &Job, patterns: &[String], result: &ActionResult) -> Result<usize> {
    let mut restored = 0;
    let keep: BTreeSet<&RelPath> = result.outputs.iter().map(|o| &o.path).collect();
    for path in Globs::new(patterns, &[])?.walk(&job.root, false)? {
        if !keep.contains(&path) {
            std::fs::remove_file(job.root.join(&path))?;
            restored += 1;
        }
    }
    for o in &result.outputs {
        let dest = job.root.join(&o.path);
        let matches = ctx.hasher.hash(&o.path).is_ok_and(|h| h == o.hash)
            && (o.link.is_some() || std::fs::metadata(&dest).is_ok_and(|m| cache::is_executable(&m) == o.executable));
        if !matches {
            match &o.link {
                Some(target) => ctx.store.restore_link(target, &dest)?,
                None => ctx.store.restore(&o.hash, &dest, o.executable)?,
            }
            restored += 1;
        }
    }
    Ok(restored)
}

fn collect_outputs(store: &Store, root: &Path, patterns: &[String]) -> Result<Vec<OutputFile>> {
    for p in patterns {
        if !files::has_glob(p) && std::fs::symlink_metadata(root.join(p)).is_err() {
            bail!("declared output `{p}` was not produced");
        }
    }
    Globs::new(patterns, &[])?
        .walk(root, false)?
        .into_iter()
        .map(|path| {
            let abs = root.join(&path);
            if std::fs::symlink_metadata(&abs)?.is_symlink() {
                let target = std::fs::read_link(&abs)?;
                let hash = files::link_hash(&target);
                let link = target.to_str().with_context(|| format!("symlink {path} points at a non-UTF-8 path"))?;
                return Ok(OutputFile { path, hash, size: 0, executable: false, link: Some(link.into()) });
            }
            let executable = std::fs::metadata(&abs).is_ok_and(|m| cache::is_executable(&m));
            let (hash, size) = store.put_file(&abs)?;
            Ok(OutputFile { path, hash, size, executable, link: None })
        })
        .collect()
}

/// The process for one step, in the task's directory and environment. Cached
/// tasks also get their key as `$GIANT_KEY`.
fn command<'a>(job: &'a Job, step: &'a Step, key: Option<&str>) -> Result<(&'a str, Command)> {
    let (prog, mut cmd) = match step {
        Step::Shell(script) => {
            let (prog, shell_args) = job.shell.split_first().context("empty shell")?;
            let mut cmd = Command::new(prog);
            cmd.args(shell_args).arg(script).arg(&job.label.name).args(&job.args);
            (prog, cmd)
        }
        Step::Argv(argv) => {
            let (prog, args) = argv.split_first().context("empty argument list in `run`")?;
            let mut cmd = Command::new(prog);
            cmd.args(args);
            (prog, cmd)
        }
    };
    cmd.current_dir(job.cwd.abs(&job.root)).envs(&job.tool_env).envs(&job.env);
    if let Some(key) = key {
        cmd.env("GIANT_KEY", key);
    }
    Ok((prog, cmd))
}

/// Run a task's `exists` check, quietly: a failing check is an ordinary answer.
fn exists(job: &Job, check: &Step, key: &str) -> Result<bool> {
    let (prog, mut cmd) = command(job, check, Some(key))?;
    let status = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    Ok(status.with_context(|| format!("starting `{prog}` for the exists check"))?.success())
}

fn run_steps(ctx: &Ctx, job: &Job, io: Io, log: Option<&Mutex<Vec<u8>>>, key: Option<&str>) -> Result<()> {
    let task = job.label.to_string();
    for step in &job.steps {
        ctx.bus.emit(Event::Command { task: task.clone(), command: step.to_string() });
        let (prog, mut cmd) = command(job, step, key)?;
        ctx.jobserver.configure_make(&mut cmd);
        let status = match io {
            Io::Inherit => {
                let status = signals::foreground(|| cmd.status()).with_context(|| format!("starting `{prog}`"))?;
                if signals::killed_by_interrupt(&status) {
                    signals::set_interrupted();
                }
                status
            }
            Io::Pipe => {
                cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
                signals::own_group(&mut cmd);
                let mut child = cmd.spawn().with_context(|| format!("starting `{prog}`"))?;
                let out = child.stdout.take().expect("piped");
                let err = child.stderr.take().expect("piped");
                signals::with_group(child.id(), || {
                    std::thread::scope(|s| {
                        s.spawn(|| pump(out, false, &task, &ctx.bus, log));
                        s.spawn(|| pump(err, true, &task, &ctx.bus, log));
                    });
                    child.wait()
                })?
            }
        };
        if !status.success() {
            return Err(StepFailed(status.code()).into());
        }
    }
    Ok(())
}

fn pump(r: impl Read, stderr: bool, task: &str, bus: &Bus, log: Option<&Mutex<Vec<u8>>>) {
    let mut reader = BufReader::new(r);
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        if let Some(log) = log {
            log.lock().unwrap().extend_from_slice(&buf);
        }
        let line = String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_string();
        bus.emit(Event::Output { task: task.to_string(), line, stderr });
        buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depfiles_narrow_only_the_kinds_they_list() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("x.d"), "out: src/a.rs\n").unwrap();
        let inputs = ["src/a.rs", "src/b.rs", "Cargo.toml"].map(|p| (p.into(), String::new())).into();
        let read = read_depfile(tmp.path(), &"".into(), "x.d", &inputs).unwrap();
        assert_eq!(read, ["Cargo.toml", "src/a.rs"].map(RelPath::from).into());
    }
}
