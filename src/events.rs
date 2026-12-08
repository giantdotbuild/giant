//! The event stream. Every UI, log file and integration is a consumer of it,
//! including the built-in terminal output.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The command ran and succeeded.
    Ok,
    /// Outputs were restored from the cache.
    Cached,
    /// Outputs on disk already matched the cache: nothing to do.
    Fresh,
    /// The `exists` check found the result elsewhere: nothing to do.
    Exists,
    Failed,
    /// Not run because a dependency failed or the build was aborted.
    Skipped,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    BuildStarted {
        version: u32,
        tasks: usize,
        jobs: usize,
    },
    TaskStarted {
        task: String,
        cacheable: bool,
        /// The task has the terminal to itself (interactive, or a lone task).
        attached: bool,
    },
    CacheHit {
        task: String,
        key: String,
        restored: usize,
        narrowed: bool,
    },
    CacheMiss {
        task: String,
        key: String,
        reasons: Vec<String>,
    },
    /// A step of a task's command is about to run.
    Command {
        task: String,
        command: String,
    },
    Output {
        task: String,
        line: String,
        stderr: bool,
    },
    /// Tasks run as one batch: one command, whose `command` and `output` events
    /// carry the lead task. A failed batch reruns each task alone, as a batch of one.
    Batched {
        lead: String,
        tasks: Vec<String>,
    },
    TaskFinished {
        task: String,
        status: Status,
        exit_code: Option<i32>,
        duration_ms: u64,
        error: Option<String>,
    },
    BuildFinished {
        ok: bool,
        duration_ms: u64,
        ran: usize,
        cached: usize,
        failed: usize,
        skipped: usize,
    },
}

pub trait Sink: Send {
    fn event(&mut self, e: &Event);
    /// Called about ten times a second while a build runs, for animation.
    fn tick(&mut self) {}
    fn finish(&mut self) {}
}

#[derive(Clone, Default)]
pub struct Bus {
    sinks: Arc<Mutex<Vec<Box<dyn Sink>>>>,
}

impl Bus {
    pub fn add(&self, sink: Box<dyn Sink>) {
        self.sinks.lock().unwrap().push(sink);
    }

    pub fn emit(&self, e: Event) {
        for s in self.sinks.lock().unwrap().iter_mut() {
            s.event(&e);
        }
    }

    pub fn tick(&self) {
        for s in self.sinks.lock().unwrap().iter_mut() {
            s.tick();
        }
    }

    pub fn finish(&self) {
        for s in self.sinks.lock().unwrap().iter_mut() {
            s.finish();
        }
    }
}

/// JSON Lines, one event per line with a millisecond timestamp.
pub struct JsonSink<W: Write + Send> {
    out: W,
}

impl<W: Write + Send> JsonSink<W> {
    pub fn new(out: W) -> Self {
        JsonSink { out }
    }
}

#[derive(Serialize)]
struct Stamped<'a> {
    ts: u128,
    #[serde(flatten)]
    event: &'a Event,
}

impl<W: Write + Send> Sink for JsonSink<W> {
    fn event(&mut self, e: &Event) {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        if let Ok(line) = serde_json::to_string(&Stamped { ts, event: e }) {
            // A broken pipe on an events consumer must not take the build down.
            let _ = writeln!(self.out, "{line}");
        }
    }

    fn finish(&mut self) {
        let _ = self.out.flush();
    }
}

/// Open a sink from a URL-ish spec: `-` (stdout), `file://path` or a bare path.
pub fn open_sink(spec: &str, root: &Path) -> Result<Box<dyn Sink>> {
    if spec == "-" {
        return Ok(Box::new(JsonSink::new(std::io::stdout())));
    }
    if spec.contains("://") && !spec.starts_with("file://") {
        bail!("unsupported event sink `{spec}` (supported: `-`, `file://path`)");
    }
    let path = root.join(spec.strip_prefix("file://").unwrap_or(spec));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening event sink {}", path.display()))?;
    Ok(Box::new(JsonSink::new(BufWriter::new(file))))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn json_lines() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let bus = Bus::default();
        bus.add(Box::new(JsonSink::new(Shared(buf.clone()))));
        bus.emit(Event::TaskStarted { task: "//:a".into(), cacheable: false, attached: false });
        bus.finish();
        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v["event"], "task_started");
        assert_eq!(v["task"], "//:a");
        assert!(v["ts"].as_u64().unwrap() > 0);
    }
}
