//! File hashing with a persistent stat cache, and glob expansion.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::relpath::RelPath;

pub fn hash_bytes(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

pub fn hash_reader(mut r: impl io::Read) -> io::Result<String> {
    let mut h = blake3::Hasher::new();
    io::copy(&mut r, &mut h)?;
    Ok(h.finalize().to_hex().to_string())
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    mtime: i128,
    size: u64,
    ino: u64,
    hash: String,
}

#[derive(Default, Serialize, Deserialize)]
struct StatCacheFile {
    written_at: i128,
    entries: HashMap<String, Entry>,
}

/// Hashes files, skipping the read when mtime, size and inode match what was
/// seen before. Entries whose mtime is too close to when the cache was written
/// are rehashed, since a write in the same clock tick would go unnoticed.
pub struct Hasher {
    root: PathBuf,
    path: PathBuf,
    loaded_written_at: i128,
    entries: Mutex<HashMap<String, Entry>>,
    dirty: AtomicBool,
}

const RACY_WINDOW_NS: i128 = 2_000_000_000;

fn nanos(t: SystemTime) -> i128 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

#[cfg(unix)]
fn inode(m: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(m)
}
#[cfg(not(unix))]
fn inode(_: &fs::Metadata) -> u64 {
    0
}

impl Hasher {
    pub fn load(root: &Path, state_dir: &Path) -> Hasher {
        let path = state_dir.join("stat-cache.json");
        let file: StatCacheFile =
            fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Hasher {
            root: root.to_path_buf(),
            path,
            loaded_written_at: file.written_at,
            entries: Mutex::new(file.entries),
            dirty: AtomicBool::new(false),
        }
    }

    /// Hash a file given by workspace-relative path.
    pub fn hash(&self, rel: &str) -> Result<String> {
        let abs = self.root.join(rel);
        let meta = fs::symlink_metadata(&abs).with_context(|| format!("reading {}", abs.display()))?;
        // A link counts by where it points, even when that's a directory or nothing.
        if meta.is_symlink() {
            return Ok(link_hash(&fs::read_link(&abs)?));
        }
        let mtime = nanos(meta.modified()?);
        let (size, ino) = (meta.len(), inode(&meta));
        if let Some(e) = self.entries.lock().unwrap().get(rel)
            && e.mtime == mtime
            && e.size == size
            && e.ino == ino
            && mtime + RACY_WINDOW_NS < self.loaded_written_at
        {
            return Ok(e.hash.clone());
        }
        let hash = hash_reader(fs::File::open(&abs).with_context(|| format!("reading {}", abs.display()))?)?;
        self.entries.lock().unwrap().insert(rel.to_string(), Entry { mtime, size, ino, hash: hash.clone() });
        self.dirty.store(true, Ordering::Relaxed);
        Ok(hash)
    }

    pub fn save(&self) -> Result<()> {
        if !self.dirty.load(Ordering::Relaxed) {
            return Ok(());
        }
        let entries = std::mem::take(&mut *self.entries.lock().unwrap());
        // Drop entries for files that no longer exist so the cache doesn't grow forever.
        let entries: HashMap<_, _> = entries.into_iter().filter(|(rel, _)| self.root.join(rel).exists()).collect();
        let file = StatCacheFile { written_at: nanos(SystemTime::now()), entries };
        write_atomic(&self.path, &serde_json::to_vec(&file)?)
    }
}

/// Whether a program is on `PATH`.
pub fn on_path(name: &str) -> bool {
    which(name).is_some()
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

/// What identifies a tool, `name` or `name args`, run from `dir`: the store path of one in the nix
/// store, otherwise what `name args` prints (`--version` without args), or `missing`. Worked out
/// once per run.
pub fn tool_fingerprint(tool: &str, dir: &Path) -> String {
    static SEEN: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
    let mut seen = SEEN.lock().unwrap();
    if let Some(f) = seen.get(tool) {
        return f.clone();
    }
    let mut words = tool.split_whitespace();
    let path = words.next().and_then(which);
    let store = path.as_ref().and_then(|p| fs::canonicalize(p).ok()).and_then(|real| {
        let entry = real.strip_prefix("/nix/store").ok()?.components().next()?;
        Some(Path::new("/nix/store").join(entry).display().to_string())
    });
    let f = match (path, store) {
        (None, _) => "missing".to_string(),
        (Some(_), Some(store)) => store,
        // Run by the name found on PATH: proxies like rustup's pick the tool by it.
        (Some(path), None) => {
            let args: Vec<_> = words.collect();
            let args = if args.is_empty() { vec!["--version"] } else { args };
            match std::process::Command::new(path).args(args).current_dir(dir).output() {
                Ok(out) => hash_bytes(&[out.stdout, out.stderr].concat()),
                Err(_) => "missing".to_string(),
            }
        }
    };
    seen.insert(tool.to_string(), f.clone());
    f
}

/// A per-label state file in `dir`.
pub fn label_file(dir: &Path, label: &crate::label::Label) -> PathBuf {
    let name = hash_bytes(label.to_string().as_bytes());
    dir.join(format!("{}.json", &name[..32]))
}

/// Set the mtime to now, which records the last use for `gc`.
pub fn touch(path: &Path) {
    let _ = fs::File::options().write(true).open(path).and_then(|f| f.set_modified(std::time::SystemTime::now()));
}

/// The hash a symlink counts with: its target, set apart from file contents.
pub fn link_hash(target: &Path) -> String {
    hash_bytes(&[b"symlink\0".as_slice(), target.as_os_str().as_encoded_bytes()].concat())
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent")?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp-{}-{}", std::process::id(), unique()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

pub fn unique() -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

/// A set of workspace-relative glob patterns with excludes.
pub struct Globs {
    include: GlobSet,
    exclude: GlobSet,
    /// Literal directory prefixes of the include patterns; the walk starts there.
    bases: Vec<String>,
}

fn glob(pattern: &str) -> Result<Glob> {
    GlobBuilder::new(pattern).literal_separator(true).build().with_context(|| format!("bad glob `{pattern}`"))
}

pub fn has_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?', '[', '{'])
}

/// The leading path segments that contain no glob metacharacters.
fn literal_prefix(pattern: &str) -> String {
    let segs: Vec<&str> = pattern.split('/').collect();
    let n = segs.iter().position(|s| has_glob(s)).unwrap_or(segs.len());
    segs[..n].join("/")
}

/// Add `p` to `set` and return its literal prefix.
fn add_pattern(set: &mut GlobSetBuilder, p: &str) -> Result<String> {
    let prefix = literal_prefix(p);
    if prefix == p {
        let lit = globset::escape(p);
        set.add(glob(&format!("{lit}/**"))?);
        set.add(glob(&lit)?);
    } else {
        set.add(glob(p)?);
    }
    Ok(prefix)
}

/// Turn a pattern written in package `pkg` into a workspace-relative one.
/// `//x` is workspace-relative already. A trailing `/` means "everything below".
pub fn to_workspace_pattern(pattern: &str, pkg: &RelPath) -> Result<String> {
    // Globs resolve like paths, so a pattern can't reach outside the workspace.
    let p = pkg.resolve(pattern)?;
    Ok(if pattern.ends_with('/') && !p.is_root() { format!("{p}/**") } else { p.into() })
}

impl Globs {
    /// Build from workspace-relative patterns. Patterns without metacharacters
    /// match the file itself or everything below a directory of that name.
    pub fn new(include: &[String], exclude: &[String]) -> Result<Globs> {
        let mut inc = GlobSetBuilder::new();
        let bases: BTreeSet<String> = include.iter().map(|p| add_pattern(&mut inc, p)).collect::<Result<_>>()?;
        let mut exc = GlobSetBuilder::new();
        for p in exclude {
            add_pattern(&mut exc, p)?;
        }
        Ok(Globs { include: inc.build()?, exclude: exc.build()?, bases: bases.into_iter().collect() })
    }

    pub fn is_match(&self, rel: &str) -> bool {
        self.include.is_match(rel) && !self.exclude.is_match(rel)
    }

    /// Files under `root` matching the set. With `respect_ignore`, files that
    /// `.gitignore` excludes are skipped while walking, but the literal prefix
    /// of a pattern is always entered: `gen/**` finds files in an ignored
    /// `gen/`, `**/*.rs` skips an ignored `target/`.
    pub fn walk(&self, root: &Path, respect_ignore: bool) -> Result<Vec<RelPath>> {
        let mut out = BTreeSet::new();
        for base in &self.bases {
            let start = root.join(base);
            let Ok(meta) = fs::metadata(&start) else { continue };
            if meta.is_file() {
                if self.is_match(base) {
                    out.insert(RelPath::parse(base)?);
                }
                continue;
            }
            let walker = ignore::WalkBuilder::new(&start)
                .standard_filters(respect_ignore)
                .hidden(false)
                .require_git(false)
                .filter_entry(not_internal)
                .build();
            for entry in walker {
                let entry = entry?;
                if !entry.file_type().is_some_and(|t| t.is_file() || t.is_symlink()) {
                    continue;
                }
                // Names that aren't UTF-8 can't be matched or named in config.
                let Ok(rel) = RelPath::under(root, entry.path()) else { continue };
                if self.is_match(&rel) {
                    out.insert(rel);
                }
            }
        }
        Ok(out.into_iter().collect())
    }
}

/// Walk filter that skips VCS metadata and giant's own state directory.
pub fn not_internal(e: &ignore::DirEntry) -> bool {
    !matches!(e.file_name().to_str(), Some(".git" | ".jj" | ".giant"))
}

/// Parse a Make-style dep file (`out: in1 in2 \` ...), as written by
/// `gcc -MD` or `rustc --emit=dep-info`. Returns the prerequisites.
pub fn parse_depfile(text: &str) -> Result<Vec<String>> {
    let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut out = Vec::new();
    for line in joined.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(colon) = find_rule_colon(line) else { bail!("malformed dep file line: {line}") };
        let mut cur = String::new();
        let mut chars = line[colon + 1..].chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.peek() == Some(&' ') => {
                    cur.push(' ');
                    chars.next();
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                c => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The `:` separating targets from prerequisites, skipping `C:\` style drive
/// letters and escaped spaces.
fn find_rule_colon(line: &str) -> Option<usize> {
    let b = line.as_bytes();
    (0..b.len()).find(|&i| {
        b[i] == b':' && !(i == 1 && b.get(2) == Some(&b'\\')) && b.get(i + 1).is_none_or(|c| c.is_ascii_whitespace())
    })
}

/// Hash every file in `files` (workspace-relative), in parallel.
pub fn hash_all(hasher: &Hasher, files: &[RelPath]) -> Result<BTreeMap<RelPath, String>> {
    let hash = |f: &RelPath| -> Result<(RelPath, String)> { Ok((f.clone(), hasher.hash(f)?)) };
    if files.len() < 64 {
        return files.iter().map(hash).collect();
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    let chunk = files.len().div_ceil(threads);
    std::thread::scope(|s| {
        let handles: Vec<_> =
            files.chunks(chunk).map(|c| s.spawn(move || c.iter().map(hash).collect::<Result<Vec<_>>>())).collect();
        let mut out = BTreeMap::new();
        for h in handles {
            out.extend(h.join().expect("hash thread panicked")?);
        }
        Ok(out)
    })
}

/// Streams `r` to `path` and returns the hash of what it wrote, without holding it in memory.
pub fn write_hashed(mut r: impl io::Read, path: &Path) -> Result<String> {
    let mut out = io::BufWriter::new(fs::File::create(path)?);
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut r, &mut Tee(&mut out, &mut hasher))?;
    io::Write::flush(&mut out)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Writes to both: the file and the hasher.
struct Tee<'a, A, B>(&'a mut A, &'a mut B);

impl<A: io::Write, B: io::Write> io::Write for Tee<'_, A, B> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write_all(buf)?;
        self.1.write_all(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_in_the_nix_store_is_its_store_path() {
        // Only where sh comes from the nix store.
        let Some(real) = which("sh").and_then(|p| fs::canonicalize(p).ok()).filter(|p| p.starts_with("/nix/store"))
        else {
            return;
        };
        let f = tool_fingerprint("sh", Path::new("/"));
        assert!(real.starts_with(&f) && f.matches('/').count() == 3, "{f}");
    }

    fn touch(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn patterns() {
        assert_eq!(to_workspace_pattern("src/**/*.rs", &"svc".into()).unwrap(), "svc/src/**/*.rs");
        assert_eq!(to_workspace_pattern("//proto/*.proto", &"svc".into()).unwrap(), "proto/*.proto");
        assert_eq!(to_workspace_pattern("gen/", &"svc".into()).unwrap(), "svc/gen/**");
        assert_eq!(to_workspace_pattern("../shared/x.h", &"svc/a".into()).unwrap(), "svc/shared/x.h");
        assert_eq!(to_workspace_pattern("Cargo.toml", &"".into()).unwrap(), "Cargo.toml");
        assert_eq!(to_workspace_pattern("../lib/*.h", &"svc/a".into()).unwrap(), "svc/lib/*.h");
        assert!(to_workspace_pattern("../*.o", &"".into()).is_err());
        assert!(to_workspace_pattern("/etc/*.conf", &"svc".into()).is_err());
    }

    #[test]
    fn walk_globs_and_excludes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(root, "a/src/main.rs", "");
        touch(root, "a/src/sub/lib.rs", "");
        touch(root, "a/src/notes.md", "");
        touch(root, "a/src/gen.rs", "");
        touch(root, "a/Cargo.toml", "");
        touch(root, "a/data/x.bin", "");
        touch(root, "a/ignored/y.rs", "");
        touch(root, ".gitignore", "ignored/\n");

        let g = Globs::new(
            &["a/src/**/*.rs".into(), "a/Cargo.toml".into(), "a/data".into(), "a/ignored/*.rs".into()],
            &["a/src/gen.rs".into()],
        )
        .unwrap();
        let files = g.walk(root, true).unwrap();
        assert_eq!(files, ["a/Cargo.toml", "a/data/x.bin", "a/ignored/y.rs", "a/src/main.rs", "a/src/sub/lib.rs"]);
        // Discovered by a broader glob, the ignored file is skipped.
        let g = Globs::new(&["a/**/*.rs".into()], &[]).unwrap();
        assert_eq!(g.walk(root, true).unwrap(), ["a/src/gen.rs", "a/src/main.rs", "a/src/sub/lib.rs"]);
        assert!(g.walk(root, false).unwrap().contains(&"a/ignored/y.rs".into()));
    }

    #[test]
    fn star_does_not_cross_directories() {
        let g = Globs::new(&["src/*.rs".into()], &[]).unwrap();
        assert!(g.is_match("src/a.rs"));
        assert!(!g.is_match("src/x/a.rs"));
    }

    #[test]
    fn hasher_detects_changes_and_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(root, "f", "one");
        let h = Hasher::load(root, &root.join(".giant"));
        let a = h.hash("f").unwrap();
        assert_eq!(a, hash_bytes(b"one"));
        touch(root, "f", "two!");
        assert_eq!(h.hash("f").unwrap(), hash_bytes(b"two!"));
        h.save().unwrap();
        let h2 = Hasher::load(root, &root.join(".giant"));
        assert_eq!(h2.hash("f").unwrap(), hash_bytes(b"two!"));
    }

    #[test]
    fn depfile() {
        let deps =
            parse_depfile("out/main.o: src/main.c \\\n  include/a.h include/with\\ space.h\nother: src/main.c\n")
                .unwrap();
        assert_eq!(deps, ["include/a.h", "include/with space.h", "src/main.c"]);
        assert!(parse_depfile("no colon here").is_err());
    }
}
