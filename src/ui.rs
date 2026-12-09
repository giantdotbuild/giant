//! The terminal renderer: a consumer of the event stream like any other.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{IsTerminal, Write};
use std::time::Instant;

use crate::events::{Event, Sink, Status};

const TAIL_LINES: usize = 40;

#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub enum Verbosity {
    Quiet,
    Normal,
    Verbose,
}

pub struct Style {
    pub color: bool,
}

impl Style {
    pub fn detect() -> Style {
        let color = std::env::var_os("NO_COLOR").is_none()
            && (std::env::var_os("CLICOLOR_FORCE").is_some() || std::io::stderr().is_terminal());
        Style { color }
    }

    /// `s` without its color codes when colors are off.
    pub fn plain<'a>(&self, s: &'a str) -> std::borrow::Cow<'a, str> {
        if self.color { s.into() } else { strip_colors(s) }
    }

    pub fn paint(&self, code: &str, s: &str) -> String {
        if self.color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }
    pub fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }
    pub fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
    pub fn red(&self, s: &str) -> String {
        self.paint("31", s)
    }
    pub fn green(&self, s: &str) -> String {
        self.paint("32", s)
    }
    pub fn cyan(&self, s: &str) -> String {
        self.paint("36", s)
    }
}

pub fn fmt_duration(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms}ms"),
        1000..60_000 => format!("{:.1}s", ms as f64 / 1000.0),
        _ => format!("{}m{:02}s", ms / 60_000, (ms / 1000) % 60),
    }
}

pub struct Terminal {
    style: Style,
    verbosity: Verbosity,
    /// Prefix output lines with the task name (more than one task can run).
    prefix: bool,
    width: usize,
    reasons: HashMap<String, String>,
    tails: HashMap<String, VecDeque<String>>,
    /// The task whose output stands for a batched task's.
    leads: HashMap<String, String>,
    /// How many tasks the batch each lead runs holds.
    batch_sizes: HashMap<String, usize>,
    failures: Vec<String>,
    tasks: usize,
    live: Option<Live>,
    progress: Progress,
    /// Streamed output gets a progress line as each task finishes.
    progress_lines: bool,
    /// Events go to stdout (`--events -`), so task output goes to stderr.
    stdout_taken: bool,
    /// Several tasks without `--stream` or `-v`: output is kept, and only a
    /// failing task's tail is printed. On a terminal the live status shows
    /// progress; elsewhere (CI, agents) the log stays short.
    buffered: bool,
}

/// The status shown at the bottom of the terminal while several tasks run:
/// one line per running task with its latest output, and a summary. Task
/// output is only printed when a task fails.
#[derive(Default)]
struct Live {
    /// Start time and latest output line of each running task.
    running: BTreeMap<String, (Instant, String)>,
    /// Tasks that have the terminal to themselves; no status while they run.
    attached: HashSet<String>,
    frame: usize,
    /// Lines on screen, to erase before printing anything else.
    drawn: usize,
}

/// How far the run is, for the live status and the progress lines of streamed output.
#[derive(Default)]
struct Progress {
    total: usize,
    done: usize,
    cached: usize,
    running: HashSet<String>,
}

impl Progress {
    fn summary(&self) -> String {
        let cached = if self.cached > 0 { format!(" · {} cached", self.cached) } else { String::new() };
        format!("{}/{} done{cached} · {} running", self.done, self.total, self.running.len())
    }
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const MAX_SHOWN: usize = 8;

const PALETTE: [&str; 6] = ["36", "33", "35", "34", "32", "96"];

impl Terminal {
    /// `runnable` is how many tasks have commands; `stream` prints all output
    /// instead of the live status, with a progress line after each task if `progress`.
    pub fn new(
        verbosity: Verbosity,
        runnable: usize,
        width: usize,
        stream: bool,
        progress: bool,
        stdout_taken: bool,
    ) -> Terminal {
        let prefix = runnable > 1;
        let live = prefix && !stream && verbosity == Verbosity::Normal && std::io::stderr().is_terminal();
        let buffered = prefix && !stream && verbosity <= Verbosity::Normal;
        Terminal {
            style: Style::detect(),
            verbosity,
            prefix,
            live: live.then(Live::default),
            progress: Progress { total: runnable, ..Default::default() },
            progress_lines: progress && prefix && !buffered && verbosity >= Verbosity::Normal,
            buffered,
            stdout_taken,
            width,
            reasons: HashMap::new(),
            tails: HashMap::new(),
            leads: HashMap::new(),
            batch_sizes: HashMap::new(),
            failures: Vec::new(),
            tasks: 0,
        }
    }

    fn name(task: &str) -> String {
        // `//:build` -> `build`, `//a/b:t` -> `a/b:t`
        let t = task.strip_prefix("//").unwrap_or(task);
        t.strip_prefix(':').unwrap_or(t).to_string()
    }

    fn colored_name(&self, task: &str) -> String {
        let name = Self::name(task);
        let i = name.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)) % PALETTE.len();
        self.style.paint(PALETTE[i], &format!("{name:<w$}", w = self.width))
    }

    fn print_tail(&self, err: &mut impl Write, task: &str) {
        let s = &self.style;
        // A batched task's output is its batch's.
        let source = self.leads.get(task).map_or(task, String::as_str);
        if let Some(tail) = self.tails.get(source).filter(|t| !t.is_empty()) {
            let title = format!("{} (last {} lines)", Self::name(task), tail.len());
            let _ = writeln!(err, "\n{} {}", s.red("──"), s.bold(&title));
            for l in tail {
                let _ = writeln!(err, "  {l}");
            }
        }
    }

    fn erase(&mut self) {
        let Some(live) = &mut self.live else { return };
        if live.drawn > 0 {
            let up = if live.drawn > 1 { format!("\x1b[{}A", live.drawn - 1) } else { String::new() };
            let _ = write!(std::io::stderr(), "\r{up}\x1b[J");
            live.drawn = 0;
        }
    }

    fn draw(&mut self) {
        let Some(live) = &self.live else { return };
        if !live.attached.is_empty() || live.running.is_empty() {
            return;
        }
        let (s, cols) = (&self.style, term_width());
        let mut lines = Vec::new();
        for (task, (start, last)) in live.running.iter().take(MAX_SHOWN) {
            let time = format!("{:>6}", fmt_duration(start.elapsed().as_millis() as u64));
            let room = cols.saturating_sub(self.width + time.len() + 5);
            let last: String = last.chars().filter(|c| !c.is_control()).take(room).collect();
            lines.push(format!("  {} {}  {}", self.colored_name(task), s.dim(&time), s.dim(&last)));
        }
        if live.running.len() > MAX_SHOWN {
            lines.push(s.dim(&format!("  … and {} more", live.running.len() - MAX_SHOWN)));
        }
        let spin = SPINNER[live.frame % SPINNER.len()];
        lines.push(format!("{} {}", s.cyan(spin), self.progress.summary()));
        // Autowrap off while drawing: long lines are clipped, so `drawn` stays right.
        let _ = write!(std::io::stderr(), "\x1b[?7l{}\x1b[?7h", lines.join("\n"));
        if let Some(live) = &mut self.live {
            live.drawn = lines.len();
        }
    }
}

impl Sink for Terminal {
    fn event(&mut self, e: &Event) {
        // Output only updates the status; the next tick redraws it.
        if self.live.is_some() && matches!(e, Event::Output { .. }) {
            return self.handle(e);
        }
        self.erase();
        self.handle(e);
        self.draw();
    }

    fn tick(&mut self) {
        if let Some(live) = &mut self.live {
            live.frame += 1;
            self.erase();
            self.draw();
        }
    }
}

impl Terminal {
    fn handle(&mut self, e: &Event) {
        let s = &self.style;
        let mut err = std::io::stderr().lock();
        match e {
            Event::BuildStarted { tasks, .. } => {
                self.tasks = *tasks;
                if self.progress_lines {
                    let _ = writeln!(err, "{}", s.dim(&format!("⋯ 0/{} done", self.progress.total)));
                }
            }
            Event::Batched { lead, tasks } => {
                for task in tasks.iter().filter(|t| *t != lead) {
                    self.leads.insert(task.clone(), lead.clone());
                    if let Some(r) = self.live.as_mut().and_then(|l| l.running.get_mut(task)) {
                        r.1 = format!("batched with {}", Self::name(lead));
                    }
                }
                self.leads.remove(lead);
                self.batch_sizes.insert(lead.clone(), tasks.len());
            }
            Event::Command { task, command } => {
                if self.verbosity >= Verbosity::Verbose || (!self.prefix && self.verbosity == Verbosity::Normal) {
                    let mut lines = command.trim().lines();
                    let first = lines.next().unwrap_or_default();
                    let more = if lines.next().is_some() { " …" } else { "" };
                    let who = if self.prefix { format!("{} ", self.colored_name(task)) } else { String::new() };
                    let _ = writeln!(err, "{who}{}", s.dim(&format!("$ {first}{more}")));
                }
            }
            Event::CacheMiss { task, reasons, .. } => {
                if let Some(r) = reasons.first() {
                    let more =
                        if reasons.len() > 1 { format!(" (+{} more)", reasons.len() - 1) } else { String::new() };
                    self.reasons.insert(task.clone(), format!("{r}{more}"));
                }
                if self.verbosity >= Verbosity::Verbose {
                    for r in reasons {
                        let _ = writeln!(err, "{} {}", self.colored_name(task), s.dim(&format!("miss: {r}")));
                    }
                }
            }
            Event::TaskStarted { task, attached, .. } => {
                self.progress.running.insert(task.clone());
                if let Some(live) = &mut self.live {
                    if *attached {
                        live.attached.insert(task.clone());
                    } else {
                        live.running.insert(task.clone(), (Instant::now(), String::new()));
                    }
                }
            }
            Event::CacheHit { .. } => {}
            Event::Output { task, line, stderr } => {
                let line = s.plain(line).into_owned();
                let tail = self.tails.entry(task.clone()).or_default();
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line.clone());
                if let Some(live) = &mut self.live {
                    if let Some(r) = live.running.get_mut(task) {
                        // The status line is clipped to the width, which counts characters.
                        r.1 = strip_colors(&line).into_owned();
                    }
                    return;
                }
                if self.buffered || self.verbosity == Verbosity::Quiet {
                    return;
                }
                let text = if self.prefix {
                    format!("{} {} {line}", self.colored_name(task), s.dim("│"))
                } else {
                    line.clone()
                };
                if self.stdout_taken || (*stderr && !self.prefix) {
                    let _ = writeln!(err, "{text}");
                } else {
                    let _ = writeln!(std::io::stdout().lock(), "{text}");
                }
            }
            Event::TaskFinished { task, status, exit_code, duration_ms, error } => {
                if let Some(live) = &mut self.live {
                    live.running.remove(task);
                    live.attached.remove(task);
                }
                let p = &mut self.progress;
                p.done += usize::from(p.running.remove(task));
                p.cached += usize::from(matches!(status, Status::Cached | Status::Fresh | Status::Exists));
                let name = self.colored_name(task);
                let reason =
                    self.reasons.remove(task).map(|r| format!(" {}", s.dim(&format!("({r})")))).unwrap_or_default();
                let line = match status {
                    Status::Ok if self.prefix || !reason.is_empty() => {
                        // A batch's time goes on its lead.
                        let time = match (self.leads.get(task), self.batch_sizes.get(task)) {
                            (Some(lead), _) => format!("batched with {}", Self::name(lead)),
                            (None, Some(&n)) if n > 1 => format!("{}, a batch of {n}", fmt_duration(*duration_ms)),
                            _ => fmt_duration(*duration_ms),
                        };
                        format!("{} {name} {}{reason}", s.green("✓"), s.dim(&time))
                    }
                    Status::Ok => return,
                    Status::Cached => format!("{} {name} {}", s.cyan("≡"), s.dim("cached")),
                    Status::Fresh => format!("{} {name} {}", s.cyan("≡"), s.dim("up to date")),
                    Status::Exists => format!("{} {name} {}", s.cyan("≡"), s.dim("exists")),
                    Status::Failed => {
                        self.failures.push(task.clone());
                        let why = match (error, exit_code) {
                            (Some(e), _) => e.clone(),
                            _ if crate::signals::interrupted() => "interrupted".into(),
                            (None, Some(c)) => format!("exited with code {c}"),
                            (None, None) => "killed by a signal".into(),
                        };
                        format!("{} {name} {}", s.red("✗"), s.red(&why))
                    }
                    Status::Skipped => format!("{} {name} {}", s.dim("-"), s.dim("skipped")),
                };
                if self.verbosity > Verbosity::Quiet || *status == Status::Failed {
                    let _ = writeln!(err, "{line}");
                }
                // Buffered output wasn't printed, so show the end of it now.
                if *status == Status::Failed && self.buffered {
                    self.print_tail(&mut err, task);
                }
                if self.progress_lines && !self.progress.running.is_empty() {
                    let _ = writeln!(err, "{}", s.dim(&format!("⋯ {}", self.progress.summary())));
                }
            }
            Event::BuildFinished { ok, duration_ms, ran, cached, failed, skipped } => {
                // When output was interleaved, repeat the end of each failed
                // task's output so the cause isn't buried.
                if self.prefix && !self.buffered {
                    for task in &self.failures {
                        self.print_tail(&mut err, task);
                    }
                }
                if self.verbosity == Verbosity::Quiet || (!self.prefix && self.tasks <= 1) {
                    return;
                }
                let mut parts = Vec::new();
                if *ran > 0 {
                    parts.push(format!("{ran} ran"));
                }
                if *cached > 0 {
                    parts.push(format!("{cached} cached"));
                }
                if *failed > 0 {
                    parts.push(s.red(&format!("{failed} failed")));
                }
                if *skipped > 0 {
                    parts.push(format!("{skipped} skipped"));
                }
                if parts.is_empty() {
                    return;
                }
                let mark = if *ok { s.green("done") } else { s.red("failed") };
                let _ = writeln!(
                    err,
                    "{mark} {} {}",
                    parts.join(", "),
                    s.dim(&format!("in {}", fmt_duration(*duration_ms)))
                );
            }
        }
    }
}

/// Columns of the terminal on stderr, or 80.
fn term_width() -> usize {
    // SAFETY: TIOCGWINSZ only writes into the winsize struct we pass.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 { ws.ws_col as usize } else { 80 }
}

/// `s` without its terminal color codes.
pub fn strip_colors(s: &str) -> std::borrow::Cow<'_, str> {
    static COLOR: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new("\x1b\\[[0-9;]*m").expect("valid"));
    COLOR.replace_all(s, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(12), "12ms");
        assert_eq!(fmt_duration(1500), "1.5s");
        assert_eq!(fmt_duration(125_000), "2m05s");
    }

    #[test]
    fn names() {
        assert_eq!(Terminal::name("//:build"), "build");
        assert_eq!(Terminal::name("//svc/api:build"), "svc/api:build");
    }
}
