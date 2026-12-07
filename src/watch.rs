//! `giant watch`: rerun tasks when the files they read change.
//!
//! Polls file metadata rather than using OS notifications: it works the same
//! everywhere and the walk is cheap for the file sets tasks declare. Cached
//! tasks watch their `inputs`; tasks without inputs watch their package.
//! Every `giant.toml` in the workspace is watched too, and the workspace is
//! reloaded on each round, so config edits take effect.

use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use crate::config;
use crate::files::Globs;
use crate::job::Job;

const POLL: Duration = Duration::from_millis(300);
const SETTLE: Duration = Duration::from_millis(100);

/// Workspace-relative include and exclude globs.
pub type Patterns = (Vec<String>, Vec<String>);

/// Patterns to watch for these jobs.
pub fn patterns(jobs: &[Job]) -> Patterns {
    let mut include = vec![format!("**/{}", config::FILE_NAME), config::FILE_NAME.to_string()];
    let mut exclude = Vec::new();
    for j in jobs {
        match &j.cache {
            Some(spec) => {
                include.extend(spec.inputs.iter().chain(&spec.workspace).cloned());
                exclude.extend(spec.outputs.iter().cloned());
            }
            None => include.push(if j.label.pkg.is_empty() { "**".into() } else { format!("{}/**", j.label.pkg) }),
        }
    }
    include.sort();
    include.dedup();
    (include, exclude)
}

/// A fingerprint of the matched files' paths, sizes and mtimes.
pub fn snapshot(root: &Path, (include, exclude): &Patterns) -> Result<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    for rel in Globs::new(include, exclude)?.walk(root, true)? {
        let meta = std::fs::metadata(root.join(&rel));
        let (size, mtime) = meta.map_or((0, None), |m| (m.len(), m.modified().ok()));
        let nanos = mtime.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        h.update(rel.as_bytes());
        h.update(&size.to_le_bytes());
        h.update(&nanos.to_le_bytes());
    }
    Ok(h.finalize())
}

/// Block until the snapshot differs from `before`, then wait for writes to
/// settle. Returns false if interrupted instead.
pub fn wait_for_change(root: &Path, patterns: &Patterns, before: blake3::Hash) -> Result<bool> {
    loop {
        std::thread::sleep(POLL);
        if crate::signals::interrupted() {
            return Ok(false);
        }
        let now = snapshot(root, patterns)?;
        if now != before {
            // Editors often write in several steps; let them finish.
            let mut last = now;
            loop {
                std::thread::sleep(SETTLE);
                let next = snapshot(root, patterns)?;
                if next == last {
                    return Ok(true);
                }
                last = next;
            }
        }
    }
}
