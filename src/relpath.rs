//! `RelPath`: a path inside the workspace, relative to its root.
//!
//! Every value is in one form: segments separated by single `/`, none of them
//! empty, `.` or `..`, no leading or trailing `/`, no NUL. `""` is the root.
//! So `root.join(path)` can never leave the workspace. The only ways to make
//! one check that: [`RelPath::parse`] for stored data (and serde, through it),
//! [`RelPath::join`] and [`RelPath::resolve`] for paths written relative to
//! another, and [`RelPath::under`] for files found on disk.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelPath(String);

impl RelPath {
    /// A path that must already be in normal form: from a cache entry, a state
    /// file or anything else that only ever holds paths giant wrote.
    pub fn parse(s: &str) -> Result<RelPath> {
        let ok = s.is_empty() || s.split('/').all(|seg| !matches!(seg, "" | "." | "..") && !seg.contains('\0'));
        if !ok {
            bail!("`{s}` isn't a path inside the workspace");
        }
        Ok(RelPath(s.to_string()))
    }

    /// `rel` taken relative to this path, with `.` and `..` resolved. Fails if
    /// it's absolute or climbs out of the workspace.
    pub fn join(&self, rel: &str) -> Result<RelPath> {
        if rel.starts_with('/') {
            bail!("`{rel}` is an absolute path; use `//` for the workspace root");
        }
        let mut segs: Vec<&str> = self.segments().collect();
        for seg in rel.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    if segs.pop().is_none() {
                        bail!("path `{rel}` escapes the workspace root");
                    }
                }
                s if s.contains('\0') => bail!("`{rel}` isn't a path inside the workspace"),
                s => segs.push(s),
            }
        }
        Ok(RelPath(segs.join("/")))
    }

    /// A path from config: like [`RelPath::join`], and `//x` is `x` from the
    /// workspace root.
    pub fn resolve(&self, rel: &str) -> Result<RelPath> {
        match rel.strip_prefix("//") {
            Some(rest) => RelPath::default().join(rest),
            None => self.join(rel),
        }
    }

    /// The workspace path of `abs`, a file or directory under `root`.
    pub fn under(root: &Path, abs: &Path) -> Result<RelPath> {
        let rel = abs.strip_prefix(root).with_context(|| format!("{} is outside the workspace", abs.display()))?;
        let s = rel.to_str().with_context(|| format!("{} isn't valid UTF-8", rel.display()))?;
        RelPath::parse(&s.replace(std::path::MAIN_SEPARATOR, "/"))
    }

    pub fn abs(&self, root: &Path) -> PathBuf {
        root.join(&self.0)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// The containing directory; the root has none.
    pub fn parent(&self) -> Option<RelPath> {
        if self.is_root() {
            return None;
        }
        Some(RelPath(self.0.rsplit_once('/').map_or("", |(d, _)| d).to_string()))
    }

    /// Is this path `dir` or inside it?
    pub fn is_under(&self, dir: &RelPath) -> bool {
        dir.is_root() || self.0 == dir.0 || self.0.strip_prefix(&dir.0).is_some_and(|r| r.starts_with('/'))
    }

    fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/').filter(|s| !s.is_empty())
    }
}

impl std::ops::Deref for RelPath {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for RelPath {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<Path> for RelPath {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for RelPath {
    type Error = anyhow::Error;
    fn try_from(s: String) -> Result<RelPath> {
        RelPath::parse(&s)
    }
}

/// For tests: a path literal, which must be valid.
#[cfg(test)]
impl From<&str> for RelPath {
    fn from(s: &str) -> RelPath {
        RelPath::parse(s).unwrap()
    }
}

#[cfg(test)]
impl PartialEq<&str> for RelPath {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl From<RelPath> for String {
    fn from(p: RelPath) -> String {
        p.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BAD: [&str; 12] =
        ["/etc/passwd", "../x", "a/../../x", "a/..", "./a", "a/./b", "a//b", "a/", "/", "..", ".", "a\0b"];

    #[test]
    fn parse_takes_only_normal_paths() {
        for ok in ["", "a", "a/b", "a.b/c..d", "...", ".hidden/x"] {
            assert_eq!(RelPath::parse(ok).unwrap().as_str(), ok);
        }
        for bad in BAD {
            assert!(RelPath::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn serde_goes_through_parse() {
        for bad in BAD {
            assert!(serde_json::from_value::<RelPath>(bad.into()).is_err(), "{bad:?}");
        }
        let p: RelPath = serde_json::from_value("a/b".into()).unwrap();
        assert_eq!(serde_json::to_value(&p).unwrap(), "a/b");
    }

    #[test]
    fn join_resolves_and_stays_inside() {
        let svc = RelPath::parse("svc/api").unwrap();
        for (rel, want) in
            [("src/x.rs", "svc/api/src/x.rs"), ("../lib", "svc/lib"), ("./a//b/", "svc/api/a/b"), ("", "svc/api")]
        {
            assert_eq!(svc.join(rel).unwrap().as_str(), want);
        }
        for bad in ["../../../x", "/etc", "a\0b"] {
            assert!(svc.join(bad).is_err(), "{bad:?}");
        }
        assert!(RelPath::default().join("..").is_err());
        // `//` only means the workspace root in config, never in a stored link.
        assert!(svc.join("//etc").is_err());
        assert_eq!(svc.resolve("//etc").unwrap().as_str(), "etc");
        assert!(svc.resolve("//../x").is_err() && svc.resolve("/etc").is_err());
    }

    #[test]
    fn under_maps_files_on_disk() {
        let root = Path::new("/ws");
        assert_eq!(RelPath::under(root, Path::new("/ws/a/b")).unwrap().as_str(), "a/b");
        assert!(RelPath::under(root, Path::new("/ws")).unwrap().is_root());
        assert!(RelPath::under(root, Path::new("/elsewhere/a")).is_err());
        assert!(RelPath::under(root, Path::new("/ws/a/../../x")).is_err());
    }

    #[test]
    fn parents_and_nesting() {
        let p = RelPath::parse("a/b/c").unwrap();
        assert_eq!(p.parent().unwrap().as_str(), "a/b");
        assert!(RelPath::parse("a").unwrap().parent().unwrap().is_root());
        assert!(RelPath::default().parent().is_none());
        assert!(p.is_under(&RelPath::parse("a/b").unwrap()) && p.is_under(&RelPath::default()));
        assert!(!RelPath::parse("ab").unwrap().is_under(&RelPath::parse("a").unwrap()));
    }
}
