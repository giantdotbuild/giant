//! The terminal renderer: a consumer of the event stream like any other.

use std::collections::{HashMap, VecDeque};
use std::io::{IsTerminal, Write};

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
    failures: Vec<(String, Option<String>)>,
    tasks: usize,
}

const PALETTE: [&str; 6] = ["36", "33", "35", "34", "32", "96"];

impl Terminal {
    pub fn new(verbosity: Verbosity, prefix: bool, width: usize) -> Terminal {
        Terminal {
            style: Style::detect(),
            verbosity,
            prefix,
            width,
            reasons: HashMap::new(),
            tails: HashMap::new(),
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
}

impl Sink for Terminal {
    fn event(&mut self, e: &Event) {
        let s = &self.style;
        let mut err = std::io::stderr().lock();
        match e {
            Event::BuildStarted { tasks, .. } => self.tasks = *tasks,
            Event::TaskStarted { .. } => {}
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
            Event::CacheHit { .. } => {}
            Event::Output { task, line, stderr } => {
                let tail = self.tails.entry(task.clone()).or_default();
                if tail.len() == TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line.clone());
                if self.verbosity == Verbosity::Quiet {
                    return;
                }
                if self.prefix {
                    let _ = writeln!(std::io::stdout().lock(), "{} {} {line}", self.colored_name(task), s.dim("│"));
                } else if *stderr {
                    let _ = writeln!(err, "{line}");
                } else {
                    let _ = writeln!(std::io::stdout().lock(), "{line}");
                }
            }
            Event::TaskFinished { task, status, exit_code, duration_ms, error } => {
                let name = self.colored_name(task);
                let reason =
                    self.reasons.remove(task).map(|r| format!(" {}", s.dim(&format!("({r})")))).unwrap_or_default();
                let line = match status {
                    Status::Ok if self.prefix || !reason.is_empty() => {
                        format!("{} {name} {}{reason}", s.green("✓"), s.dim(&fmt_duration(*duration_ms)))
                    }
                    Status::Ok => return,
                    Status::Cached => format!("{} {name} {}", s.cyan("≡"), s.dim("cached")),
                    Status::Fresh => format!("{} {name} {}", s.cyan("≡"), s.dim("up to date")),
                    Status::Failed => {
                        self.failures.push((task.clone(), error.clone()));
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
            }
            Event::BuildFinished { ok, duration_ms, ran, cached, failed, skipped } => {
                // When output was interleaved, repeat the end of each failed
                // task's output so the cause isn't buried.
                if self.prefix {
                    for (task, _) in &self.failures {
                        if let Some(tail) = self.tails.get(task).filter(|t| !t.is_empty()) {
                            let _ = writeln!(
                                err,
                                "\n{} {}",
                                s.red("──"),
                                s.bold(&format!("{} (last {} lines)", Self::name(task), tail.len()))
                            );
                            for l in tail {
                                let _ = writeln!(err, "  {l}");
                            }
                        }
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
