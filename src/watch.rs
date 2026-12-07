//! `giant watch`: rerun tasks when the files they read change.
//!
//! Polls file metadata rather than using OS notifications: it works the same
//! everywhere and the walk is cheap for the file sets tasks declare. Cached
//! tasks watch their `inputs`; tasks without inputs watch their package.
//! Every `giant.toml` in the workspace is watched too, and the workspace is
//! reloaded on each round, so config edits take effect.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Result;

use crate::config;
use crate::files::Globs;
use crate::job::Job;

const POLL: Duration = Duration::from_millis(300);
const SETTLE: Duration = Duration::from_millis(100);

/// Workspace-relative include and exclude globs.
pub type Patterns = (Vec<String>, Vec<String>);

/// What a round watches. Inputs of cached tasks (and every `giant.toml`)
/// compare against a snapshot from before the run, so an edit saved while the
/// tasks ran still counts. The packages of tasks without inputs compare against
/// one from after, since those tasks may write there themselves.
pub struct Watched {
    pub inputs: Patterns,
    pub owned: Patterns,
}

/// What to watch for these jobs.
pub fn watched(jobs: &[Job]) -> Watched {
    let mut include = vec![format!("**/{}", config::FILE_NAME), config::FILE_NAME.to_string()];
    let (mut exclude, mut owned) = (Vec::new(), Vec::new());
    for j in jobs {
        match &j.cache {
            Some(spec) => {
                include.extend(spec.inputs.iter().chain(&spec.workspace).cloned());
                exclude.extend(spec.outputs.iter().cloned());
            }
            None => owned.push(if j.label.pkg.is_empty() { "**".into() } else { format!("{}/**", j.label.pkg) }),
        }
    }
    include.sort();
    include.dedup();
    owned.sort();
    owned.dedup();
    exclude.extend(owned.iter().cloned());
    Watched { inputs: (include, exclude), owned: (owned, Vec::new()) }
}

/// The directory to watch when the workspace can't be loaded: the outermost
/// one with a `giant.toml`, so fixing a parent's config is noticed.
pub fn fallback_root(cwd: &Path) -> PathBuf {
    cwd.ancestors().filter(|d| d.join(config::FILE_NAME).is_file()).last().unwrap_or(cwd).to_path_buf()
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

/// Both snapshots of `watched`. A failed walk (a directory removed mid-walk)
/// counts as no change, to be looked at again on the next poll.
pub fn snapshots(root: &Path, watched: &Watched) -> Option<(blake3::Hash, blake3::Hash)> {
    Some((snapshot(root, &watched.inputs).ok()?, snapshot(root, &watched.owned).ok()?))
}

/// Block until the snapshots differ from `before`, then wait for writes to
/// settle. Returns false if interrupted instead.
pub fn wait_for_change(root: &Path, watched: &Watched, before: Option<(blake3::Hash, blake3::Hash)>) -> bool {
    loop {
        if crate::signals::interrupted() {
            return false;
        }
        let now = snapshots(root, watched);
        if now.is_some() && now != before {
            // Editors often write in several steps; let them finish.
            let mut last = now;
            loop {
                std::thread::sleep(SETTLE);
                let next = snapshots(root, watched);
                if next.is_some() && next == last {
                    return true;
                }
                last = next;
            }
        }
        std::thread::sleep(POLL);
    }
}
