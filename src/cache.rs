//! Content-addressed storage and the action cache.
//!
//! Layout under the cache directory:
//! - `cas/<aa>/<hash>`: blobs, named by their BLAKE3 hash
//! - `ac/<aa>/<key>.json`: action results, named by action key
//!
//! The same layout is used for the optional remote: an HTTP server with PUT
//! support (`giant cache serve`, nginx with WebDAV) or an S3 bucket. Blobs
//! there are zstd-compressed and named `<hash>.zst`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::files::{self, write_atomic};
use crate::relpath::RelPath;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutputFile {
    pub path: RelPath,
    pub hash: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
    /// A symlink's target. `hash` is then [`files::link_hash`] of it, not a blob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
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

    /// Entries can come from a shared remote, so none may point outside the
    /// workspace or the store. Output paths are checked as they're parsed; this
    /// adds hex hashes, links pointing inside the workspace, and no output under
    /// a link.
    fn is_safe(&self) -> bool {
        let hex = |h: &str| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let links: Vec<&RelPath> = self.outputs.iter().filter(|o| o.link.is_some()).map(|o| &o.path).collect();
        self.outputs.iter().all(|o| {
            hex(&o.hash)
                && !o.path.is_root()
                && o.link.as_ref().is_none_or(|t| o.path.parent().unwrap_or_default().join(t).is_ok())
                && !links.iter().any(|l| o.path != **l && o.path.is_under(l))
        }) && self.log.iter().all(|h| hex(h))
    }

    /// Every blob the result refers to: outputs and the log.
    fn blobs(&self) -> impl Iterator<Item = &String> {
        self.outputs.iter().filter(|o| o.link.is_none()).map(|o| &o.hash).chain(&self.log)
    }
}

pub struct Store {
    dir: PathBuf,
    remote: Option<Remote>,
}

struct Remote {
    /// As configured: `http(s)://...` or `s3://bucket/prefix`.
    url: String,
    target: Target,
    upload: bool,
    warned: AtomicBool,
    agent: ureq::Agent,
}

enum Target {
    /// `auth` is the `Authorization` header, from `GIANT_CACHE_TOKEN`.
    Http { base: String, auth: Option<String> },
    /// Requests go out as presigned URLs. Credentials come from `AWS_*`, and
    /// the endpoint from `AWS_ENDPOINT_URL` (MinIO, R2...) or AWS's for the region.
    S3 { bucket: rusty_s3::Bucket, creds: Option<rusty_s3::Credentials>, prefix: String },
}

impl Target {
    fn parse(remote: &str, var: impl Fn(&str) -> Option<String>) -> Result<Target> {
        let env = |k: &str| var(k).filter(|v| !v.is_empty());
        let Some(rest) = remote.strip_prefix("s3://") else {
            let auth = env("GIANT_CACHE_TOKEN").map(|t| format!("Bearer {t}"));
            return Ok(Target::Http { base: remote.trim_end_matches('/').to_string(), auth });
        };
        let (name, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let region = env("AWS_REGION").or_else(|| env("AWS_DEFAULT_REGION")).unwrap_or_else(|| "us-east-1".into());
        let (endpoint, style) = match env("AWS_ENDPOINT_URL") {
            Some(e) => (e, rusty_s3::UrlStyle::Path),
            None => (format!("https://s3.{region}.amazonaws.com"), rusty_s3::UrlStyle::VirtualHost),
        };
        let bucket = rusty_s3::Bucket::new(endpoint.parse()?, style, name.to_string(), region)?;
        let prefix = prefix.trim_matches('/');
        let prefix = if prefix.is_empty() { String::new() } else { format!("{prefix}/") };
        let creds = env("AWS_ACCESS_KEY_ID").zip(env("AWS_SECRET_ACCESS_KEY")).map(|(key, secret)| {
            match env("AWS_SESSION_TOKEN") {
                Some(token) => rusty_s3::Credentials::new_with_token(key, secret, token),
                None => rusty_s3::Credentials::new(key, secret),
            }
        });
        Ok(Target::S3 { bucket, creds, prefix })
    }
}

/// zstd's default: about 450MB/s on one core, and a fifth of the size for binaries.
const ZSTD_LEVEL: i32 = 3;

fn shard(kind: &str, name: &str) -> String {
    format!("{kind}/{}/{name}", &name[..2.min(name.len())])
}

fn action_shard(key: &str) -> String {
    shard("ac", &format!("{key}.json"))
}

impl Store {
    pub fn open(dir: PathBuf, remote: Option<String>, upload: bool) -> Store {
        let remote = remote.and_then(|url| match Target::parse(&url, |k| std::env::var(k).ok()) {
            Ok(target) => Some(Remote {
                url,
                target,
                upload,
                warned: Default::default(),
                agent: ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(30)))
                    .http_status_as_error(false)
                    .build()
                    .into(),
            }),
            Err(e) => {
                eprintln!("giant: warning: ignoring remote cache {url}: {e:#}");
                None
            }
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

    /// The remote as configured, and whether we upload to it.
    pub fn remote(&self) -> Option<(&str, bool)> {
        self.remote.as_ref().map(|r| (r.url.as_str(), r.upload))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn blob_path(&self, hash: &str) -> PathBuf {
        self.dir.join(shard("cas", hash))
    }

    fn action_path(&self, key: &str) -> PathBuf {
        self.dir.join(action_shard(key))
    }

    pub fn get_action(&self, key: &str) -> Option<ActionResult> {
        let path = self.action_path(key);
        let local: Option<ActionResult> = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
        // A local entry whose blobs went missing is a miss, not a failure.
        if let Some(r) = local.filter(|r| r.is_safe() && r.blobs().all(|h| self.blob_path(h).exists())) {
            files::touch(&path);
            return Some(r);
        }
        let remote = self.remote.as_ref()?;
        let bytes = remote.get(&action_shard(key))?;
        let result: ActionResult = serde_json::from_slice(&bytes).ok().filter(ActionResult::is_safe)?;
        // Only trust a remote entry once every blob it names is local.
        for hash in result.blobs() {
            if !self.blob_path(hash).exists() {
                self.fetch_blob(remote, hash)?;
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
                    let blob = zstd::encode_all(fs::File::open(self.blob_path(hash))?, ZSTD_LEVEL)?;
                    remote.put(&format!("{}.zst", shard("cas", hash)), &blob)?;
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

    /// Streams a blob from the remote to the store, checking its hash on the way.
    fn fetch_blob(&self, remote: &Remote, hash: &str) -> Option<()> {
        let path = shard("cas", hash);
        let tmp = self.tmp_path().ok()?;
        let got = match remote.reader(&format!("{path}.zst")) {
            Some(r) => files::write_hashed(zstd::Decoder::new(r).ok()?, &tmp),
            // As giant stored blobs before it compressed them.
            None => files::write_hashed(remote.reader(&path)?, &tmp),
        };
        let dest = self.blob_path(hash);
        let ok = got.is_ok_and(|h| h == hash)
            && fs::create_dir_all(dest.parent().expect("blob path has a parent")).is_ok()
            && fs::rename(&tmp, &dest).is_ok();
        if !ok {
            let _ = fs::remove_file(&tmp);
        }
        ok.then_some(())
    }

    /// A fresh path to write to before renaming into the store.
    fn tmp_path(&self) -> Result<PathBuf> {
        let dir = self.dir.join("tmp");
        fs::create_dir_all(&dir)?;
        Ok(dir.join(format!("{}-{}", std::process::id(), files::unique())))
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
        let tmp = self.tmp_path()?;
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

    pub fn restore_link(&self, target: &str, dest: &Path) -> Result<()> {
        let dir = dest.parent().context("output has no parent dir")?;
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".giant-tmp-{}-{}", std::process::id(), files::unique()));
        std::os::unix::fs::symlink(target, &tmp)?;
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
        (files_under(&self.dir.join("ac")).len(), files_under(&self.dir.join("cas")).len(), dir_size(&self.dir))
    }

    /// Evict action entries unused for longer than `max_age`, then the least
    /// recently used ones until the cache fits in `max_bytes`, then every blob
    /// no remaining entry refers to. Blobs written in the last hour are kept so
    /// a build running alongside doesn't lose what it just stored.
    pub fn gc(&self, max_bytes: Option<u64>, max_age: Option<Duration>) -> Result<GcStats> {
        let now = SystemTime::now();
        let age = |t: SystemTime| now.duration_since(t).unwrap_or_default();

        struct Entry {
            used: SystemTime,
            path: PathBuf,
            size: u64,
            blobs: Vec<String>,
        }
        // A cache server also holds sccache's and Gradle's entries: self-contained
        // files, evicted in the same least-recently-used order.
        let standalone = ["sccache", "gradle"].iter().flat_map(|d| files_under(&self.dir.join(d))).map(|p| (p, false));
        let mut entries: Vec<Entry> = files_under(&self.dir.join("ac"))
            .into_iter()
            .map(|p| (p, true))
            .chain(standalone)
            .filter_map(|(path, action)| {
                let meta = fs::metadata(&path).ok()?;
                let blobs = action
                    .then(|| fs::read(&path).ok())
                    .flatten()
                    .and_then(|b| serde_json::from_slice::<ActionResult>(&b).ok())
                    .map(|r| r.blobs().cloned().collect())
                    .unwrap_or_default();
                Some(Entry { used: meta.modified().ok()?, path, size: meta.len(), blobs })
            })
            .collect();
        entries.sort_by_key(|e| e.used);

        let mut blob_sizes: HashMap<String, u64> = HashMap::new();
        let mut recent: HashSet<String> = HashSet::new();
        for path in files_under(&self.dir.join("cas")) {
            let (Some(name), Ok(meta)) = (path.file_name().and_then(|n| n.to_str()), fs::metadata(&path)) else {
                continue;
            };
            let name = name.to_string();
            if meta.modified().is_ok_and(|m| age(m) < Duration::from_secs(3600)) {
                recent.insert(name.clone());
            }
            blob_sizes.insert(name, meta.len());
        }
        let mut refs: HashMap<&str, usize> = HashMap::new();
        for b in entries.iter().flat_map(|e| &e.blobs) {
            *refs.entry(b).or_default() += 1;
        }
        let mut total: u64 =
            entries.iter().map(|e| e.size).sum::<u64>() + refs.keys().filter_map(|b| blob_sizes.get(*b)).sum::<u64>();

        let mut stats = GcStats::default();
        for e in &entries {
            let expired = max_age.is_some_and(|max| age(e.used) > max);
            let over = max_bytes.is_some_and(|max| total > max);
            if !expired && !over {
                break;
            }
            fs::remove_file(&e.path)?;
            stats.actions += 1;
            stats.freed += e.size;
            total -= e.size;
            for b in &e.blobs {
                let n = refs.get_mut(b.as_str()).expect("counted above");
                *n -= 1;
                if *n == 0 {
                    refs.remove(b.as_str());
                    total -= blob_sizes.get(b).copied().unwrap_or(0);
                }
            }
        }
        for (name, size) in &blob_sizes {
            if !refs.contains_key(name.as_str()) && !recent.contains(name) {
                fs::remove_file(self.blob_path(name))?;
                stats.blobs += 1;
                stats.freed += size;
            }
        }
        Ok(stats)
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct GcStats {
    pub actions: usize,
    pub blobs: usize,
    pub freed: u64,
}

fn files_under(p: &Path) -> Vec<PathBuf> {
    ignore::WalkBuilder::new(p)
        .standard_filters(false)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(ignore::DirEntry::into_path)
        .collect()
}

fn dir_size(p: &Path) -> u64 {
    files_under(p).iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum()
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
    /// The URL for `path`, and the `Authorization` header to send with it.
    fn request(&self, put: bool, path: &str) -> (String, Option<&str>) {
        use rusty_s3::S3Action;
        match &self.target {
            Target::Http { base, auth } => (format!("{base}/{path}"), auth.as_deref()),
            Target::S3 { bucket, creds, prefix } => {
                let key = format!("{prefix}{path}");
                let ttl = Duration::from_secs(600);
                let url = if put {
                    bucket.put_object(creds.as_ref(), &key).sign(ttl)
                } else {
                    bucket.get_object(creds.as_ref(), &key).sign(ttl)
                };
                (url.to_string(), None)
            }
        }
    }

    fn authorize<B>(req: ureq::RequestBuilder<B>, auth: Option<&str>) -> ureq::RequestBuilder<B> {
        match auth {
            Some(a) => req.header("Authorization", a),
            None => req,
        }
    }

    fn reader(&self, path: &str) -> Option<impl Read + use<>> {
        let (url, auth) = self.request(false, path);
        let resp = Self::authorize(self.agent.get(&url), auth).call().ok()?;
        (resp.status() == 200).then(|| resp.into_body().into_reader())
    }

    fn get(&self, path: &str) -> Option<Vec<u8>> {
        let mut buf = Vec::new();
        self.reader(path)?.read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let (url, auth) = self.request(true, path);
        let resp =
            Self::authorize(self.agent.put(&url), auth).send(bytes).with_context(|| format!("uploading {path}"))?;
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
    fn unsafe_or_incomplete_entries_are_misses() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().to_path_buf(), None, true);
        let hash = store.put_bytes(b"x").unwrap();
        // Raw JSON, as a remote might send it: bad paths can't be built as values.
        let file =
            |path: &str, hash: &str| serde_json::json!({ "path": path, "hash": hash, "size": 1, "executable": false });
        let link = |path: &str, target: &str| {
            let hash = files::link_hash(Path::new(target));
            serde_json::json!({ "path": path, "hash": hash, "size": 0, "executable": false, "link": target })
        };
        let entry = |outputs: Vec<serde_json::Value>| serde_json::json!({ "outputs": outputs, "duration_ms": 0 });
        let through = entry(vec![link("out/l", "../src"), file("out/l/x", &hash)]);
        let cases = [
            ("ok", entry(vec![file("out/x", &hash)]), true),
            ("through a link", through, false),
            ("parent", entry(vec![file("../x", &hash)]), false),
            ("absolute", entry(vec![file("/etc/x", &hash)]), false),
            ("unnormalized", entry(vec![file("out/../../x", &hash)]), false),
            ("dot segment", entry(vec![file("out/./x", &hash)]), false),
            ("double slash", entry(vec![file("out//x", &hash)]), false),
            ("root", entry(vec![file("", &hash)]), false),
            ("hash path", entry(vec![file("out/x", "../../secret")]), false),
            ("missing blob", entry(vec![file("out/x", &"ab".repeat(32))]), false),
            ("link out", entry(vec![link("out/l", "../../x")]), false),
            ("absolute link", entry(vec![link("out/l", "/etc")]), false),
            ("link in", entry(vec![link("out/l", "../src")]), true),
        ];
        for (key, result, hit) in cases {
            write_atomic(&store.action_path(key), &serde_json::to_vec(&result).unwrap()).unwrap();
            assert_eq!(store.get_action(key).is_some(), hit, "{key}");
        }
    }

    #[test]
    fn s3_remotes() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        let url = |t: &Target| match t {
            Target::S3 { bucket, prefix, creds } => (bucket.base_url().to_string(), prefix.clone(), creds.is_some()),
            Target::Http { .. } => panic!("not s3"),
        };
        let custom =
            Target::parse("s3://cache/team/proj/", env(&[("AWS_ENDPOINT_URL", "http://127.0.0.1:9000")])).unwrap();
        assert_eq!(url(&custom), ("http://127.0.0.1:9000/cache/".into(), "team/proj/".into(), false));
        let aws = Target::parse(
            "s3://cache",
            env(&[("AWS_REGION", "eu-north-1"), ("AWS_ACCESS_KEY_ID", "k"), ("AWS_SECRET_ACCESS_KEY", "s")]),
        )
        .unwrap();
        assert_eq!(url(&aws), ("https://cache.s3.eu-north-1.amazonaws.com/".into(), String::new(), true));
        assert!(
            matches!(Target::parse("http://c:7878/", env(&[])).unwrap(), Target::Http { base, .. } if base == "http://c:7878")
        );
    }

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
            outputs: vec![OutputFile { path: "f".into(), hash: hash.clone(), size, executable: true, link: None }],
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
    fn gc_evicts_least_recently_used() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("cache"), None, true);
        let entry = |key: &str, content: &[u8], age_secs: u64| {
            let hash = store.put_bytes(content).unwrap();
            let r = ActionResult {
                outputs: vec![OutputFile {
                    path: key.into(),
                    hash: hash.clone(),
                    size: content.len() as u64,
                    executable: false,
                    link: None,
                }],
                log: None,
                duration_ms: 0,
            };
            store.put_action(key, &r).unwrap();
            let old = SystemTime::now() - Duration::from_secs(age_secs);
            fs::File::options().write(true).open(store.action_path(key)).unwrap().set_modified(old).unwrap();
            hash
        };
        let old = entry("k1", &[1; 1000], 100 * 86400);
        let shared = entry("k2", &[2; 1000], 50);
        entry("k3", &[2; 1000], 10);
        let orphan = store.put_bytes(b"orphan").unwrap();
        // Make the orphan look old enough to collect.
        let past = SystemTime::now() - Duration::from_secs(7200);
        fs::File::options().write(true).open(store.blob_path(&orphan)).unwrap().set_modified(past).unwrap();
        fs::File::options().write(true).open(store.blob_path(&old)).unwrap().set_modified(past).unwrap();

        let stats = store.gc(None, Some(Duration::from_secs(30 * 86400))).unwrap();
        assert_eq!((stats.actions, stats.blobs), (1, 2));
        assert!(store.get_action("k1").is_none());
        assert!(!store.blob_path(&old).exists());

        // Size limit: drop the older of the two entries sharing a blob; the blob stays.
        store.gc(Some(1200), None).unwrap();
        assert!(store.get_action("k2").is_none());
        assert!(store.get_action("k3").is_some());
        assert!(store.blob_path(&shared).exists());
    }

    #[test]
    fn gc_evicts_old_sccache_and_gradle_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().to_path_buf(), None, true);
        let (old, new) = (tmp.path().join("sccache/a/b/c/abc1"), tmp.path().join("sccache/a/b/d/abd1"));
        let (old_gradle, new_gradle) = (tmp.path().join("gradle/0a/0a1"), tmp.path().join("gradle/0b/0b1"));
        for p in [&old, &new, &old_gradle, &new_gradle] {
            write_atomic(p, b"artifact").unwrap();
        }
        let past = SystemTime::now() - Duration::from_secs(40 * 86400);
        for p in [&old, &old_gradle] {
            fs::File::options().write(true).open(p).unwrap().set_modified(past).unwrap();
        }
        assert_eq!(store.gc(None, Some(Duration::from_secs(30 * 86400))).unwrap().actions, 2);
        assert!(!old.exists() && new.exists() && !old_gradle.exists() && new_gradle.exists());
    }

    #[test]
    fn output_digest_ignores_log_and_duration() {
        let o = vec![OutputFile { path: "a".into(), hash: "h".into(), size: 1, executable: false, link: None }];
        let a = ActionResult { outputs: o.clone(), log: None, duration_ms: 1 };
        let b = ActionResult { outputs: o, log: Some("x".into()), duration_ms: 99 };
        assert_eq!(a.output_digest(), b.output_digest());
    }
}
