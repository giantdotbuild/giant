//! Content-addressed storage and the action cache.
//!
//! Layout under the cache directory:
//! - `cas/<aa>/<hash>`: blobs, named by their BLAKE3 hash
//! - `ac/<aa>/<key>.json`: action results, named by action key
//!
//! The same layout is used for the optional HTTP remote, so any static file
//! server with PUT support (or an S3 bucket behind a proxy) works.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::files::{self, write_atomic};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutputFile {
    /// Workspace-relative.
    pub path: String,
    pub hash: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionResult {
    pub outputs: Vec<OutputFile>,
    /// Combined stdout/stderr of the run, replayed on a cache hit.
    pub log: Option<String>,
    pub duration_ms: u64,
}

impl ActionResult {
    /// Digest of the outputs alone. Dependents key on this, so a rerun that
    /// produces identical outputs doesn't invalidate them (early cutoff).
    pub fn output_digest(&self) -> String {
        let mut h = blake3::Hasher::new();
        for o in &self.outputs {
            h.update(o.path.as_bytes());
            h.update(b"\0");
            h.update(o.hash.as_bytes());
            h.update(if o.executable { b"x\n" } else { b"-\n" });
        }
        h.finalize().to_hex().to_string()
    }

    /// Every blob the result refers to: outputs and the log.
    fn blobs(&self) -> impl Iterator<Item = &String> {
        self.outputs.iter().map(|o| &o.hash).chain(&self.log)
    }
}

pub struct Store {
    dir: PathBuf,
    remote: Option<Remote>,
}

struct Remote {
    base: String,
    upload: bool,
    /// `Authorization` header value, from `GIANT_CACHE_TOKEN`.
    auth: Option<String>,
    warned: AtomicBool,
    agent: ureq::Agent,
}

fn shard(kind: &str, name: &str) -> String {
    format!("{kind}/{}/{name}", &name[..2.min(name.len())])
}

fn action_shard(key: &str) -> String {
    shard("ac", &format!("{key}.json"))
}

impl Store {
    pub fn open(dir: PathBuf, remote: Option<String>, upload: bool) -> Store {
        let remote = remote.map(|base| Remote {
            base: base.trim_end_matches('/').to_string(),
            upload,
            auth: std::env::var("GIANT_CACHE_TOKEN").ok().filter(|t| !t.is_empty()).map(|t| format!("Bearer {t}")),
            warned: Default::default(),
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(std::time::Duration::from_secs(30)))
                .http_status_as_error(false)
                .build()
                .into(),
        });
        Store { dir, remote }
    }

    pub fn default_dir() -> PathBuf {
        if let Some(d) = std::env::var_os("GIANT_CACHE_DIR") {
            return PathBuf::from(d);
        }
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("giant")
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        self.dir.join(shard("cas", hash))
    }

    fn action_path(&self, key: &str) -> PathBuf {
        self.dir.join(action_shard(key))
    }

    pub fn get_action(&self, key: &str) -> Option<ActionResult> {
        let path = self.action_path(key);
        if let Some(r) = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            return Some(r);
        }
        let remote = self.remote.as_ref()?;
        let bytes = remote.get(&action_shard(key))?;
        let result: ActionResult = serde_json::from_slice(&bytes).ok()?;
        // Only trust a remote entry once every blob it names is local.
        for hash in result.blobs() {
            if !self.blob_path(hash).exists() {
                let blob = remote.get(&shard("cas", hash))?;
                if files::hash_bytes(&blob) != *hash {
                    return None;
                }
                write_atomic(&self.blob_path(hash), &blob).ok()?;
            }
        }
        write_atomic(&path, &bytes).ok()?;
        Some(result)
    }

    pub fn put_action(&self, key: &str, result: &ActionResult) -> Result<()> {
        let bytes = serde_json::to_vec(result)?;
        write_atomic(&self.action_path(key), &bytes)?;
        if let Some(remote) = self.remote.as_ref().filter(|r| r.upload) {
            // A flaky or misconfigured remote must not fail the build: warn once
            // and carry on with the local cache.
            let upload = || -> Result<()> {
                for hash in result.blobs() {
                    remote.put(&shard("cas", hash), &fs::read(self.blob_path(hash))?)?;
                }
                remote.put(&action_shard(key), &bytes)
            };
            if let Err(e) = upload()
                && !remote.warned.swap(true, Ordering::Relaxed)
            {
                eprintln!("giant: warning: remote cache upload failed: {e:#}");
            }
        }
        Ok(())
    }

    pub fn put_bytes(&self, bytes: &[u8]) -> Result<String> {
        let hash = files::hash_bytes(bytes);
        let path = self.blob_path(&hash);
        if !path.exists() {
            write_atomic(&path, bytes)?;
        }
        Ok(hash)
    }

    /// Copy a file into the store. The hash is computed from the copy, so a file
    /// changing underneath us can't produce a mismatched entry.
    pub fn put_file(&self, src: &Path) -> Result<(String, u64)> {
        let tmp_dir = self.dir.join("tmp");
        fs::create_dir_all(&tmp_dir)?;
        let tmp = tmp_dir.join(format!("{}-{}", std::process::id(), files::unique()));
        let size = fs::copy(src, &tmp).with_context(|| format!("caching {}", src.display()))?;
        let hash = files::hash_reader(fs::File::open(&tmp)?)?;
        let dest = self.blob_path(&hash);
        if dest.exists() {
            fs::remove_file(&tmp)?;
        } else {
            fs::create_dir_all(dest.parent().expect("blob path has a parent"))?;
            fs::rename(&tmp, &dest)?;
        }
        Ok((hash, size))
    }

    pub fn read_blob(&self, hash: &str) -> Result<Vec<u8>> {
        fs::read(self.blob_path(hash)).with_context(|| format!("missing blob {hash}"))
    }

    /// Materialize a blob at `dest`, replacing whatever is there.
    pub fn restore(&self, hash: &str, dest: &Path, executable: bool) -> Result<()> {
        let src = self.blob_path(hash);
        if !src.exists() {
            bail!("cache blob {hash} for {} is missing", dest.display());
        }
        let dir = dest.parent().context("output has no parent dir")?;
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".giant-tmp-{}-{}", std::process::id(), files::unique()));
        fs::copy(&src, &tmp)?;
        set_executable(&tmp, executable)?;
        fs::rename(&tmp, dest).with_context(|| format!("restoring {}", dest.display()))?;
        Ok(())
    }

    /// Delete everything. Returns bytes freed.
    pub fn clean(&self) -> Result<u64> {
        let size = dir_size(&self.dir);
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir)?;
        }
        Ok(size)
    }

    pub fn stats(&self) -> (usize, usize, u64) {
        let count = |p: PathBuf| {
            ignore::WalkBuilder::new(p)
                .standard_filters(false)
                .build()
                .flatten()
                .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
                .count()
        };
        (count(self.dir.join("ac")), count(self.dir.join("cas")), dir_size(&self.dir))
    }
}

fn dir_size(p: &Path) -> u64 {
    ignore::WalkBuilder::new(p)
        .standard_filters(false)
        .build()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

#[cfg(unix)]
pub fn set_executable(p: &Path, exec: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if exec { 0o755 } else { 0o644 };
    fs::set_permissions(p, fs::Permissions::from_mode(mode))?;
    Ok(())
}
#[cfg(not(unix))]
pub fn set_executable(_: &Path, _: bool) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
pub fn is_executable(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}
#[cfg(not(unix))]
pub fn is_executable(_: &fs::Metadata) -> bool {
    false
}

impl Remote {
    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }

    fn authorize<B>(&self, req: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        match &self.auth {
            Some(a) => req.header("Authorization", a),
            None => req,
        }
    }

    fn get(&self, path: &str) -> Option<Vec<u8>> {
        let mut resp = self.authorize(self.agent.get(&self.url(path))).call().ok()?;
        if resp.status() != 200 {
            return None;
        }
        let mut buf = Vec::new();
        resp.body_mut().as_reader().read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let resp =
            self.authorize(self.agent.put(&self.url(path))).send(bytes).with_context(|| format!("uploading {path}"))?;
        if !resp.status().is_success() {
            bail!("remote cache rejected {path}: HTTP {}", resp.status());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("cache"), None, true);
        let src = tmp.path().join("f");
        fs::write(&src, "hello").unwrap();
        let (hash, size) = store.put_file(&src).unwrap();
        assert_eq!(size, 5);
        assert_eq!(hash, files::hash_bytes(b"hello"));

        let result = ActionResult {
            outputs: vec![OutputFile { path: "f".into(), hash: hash.clone(), size, executable: true }],
            log: Some(store.put_bytes(b"log").unwrap()),
            duration_ms: 1,
        };
        store.put_action("k1", &result).unwrap();
        let got = store.get_action("k1").unwrap();
        assert_eq!(got.outputs, result.outputs);
        assert!(store.get_action("k2").is_none());

        let dest = tmp.path().join("out/f");
        store.restore(&hash, &dest, true).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "hello");
        assert!(is_executable(&fs::metadata(&dest).unwrap()));
    }

    #[test]
    fn output_digest_ignores_log_and_duration() {
        let o = vec![OutputFile { path: "a".into(), hash: "h".into(), size: 1, executable: false }];
        let a = ActionResult { outputs: o.clone(), log: None, duration_ms: 1 };
        let b = ActionResult { outputs: o, log: Some("x".into()), duration_ms: 99 };
        assert_eq!(a.output_digest(), b.output_digest());
    }
}
