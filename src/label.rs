//! Task labels: `//pkg/path:task`.
//!
//! A label names one task in one package. The package is the directory holding a
//! `giant.toml`, written relative to the workspace root (`""` for the root itself).

use std::fmt;

use anyhow::{Result, bail};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
pub struct Label {
    pub pkg: String,
    pub name: String,
}

impl Label {
    pub fn new(pkg: impl Into<String>, name: impl Into<String>) -> Self {
        Label { pkg: pkg.into(), name: name.into() }
    }

    /// Short form for humans: `build` for root tasks, `svc/api:build` otherwise.
    pub fn short(&self) -> String {
        if self.pkg.is_empty() { self.name.clone() } else { format!("{}:{}", self.pkg, self.name) }
    }
}

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "//{}:{}", self.pkg, self.name)
    }
}

/// A reference to one or more tasks, as written in config or on the command line,
/// before it is resolved against the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskRef {
    /// `build`: a bare name, looked up in the context package.
    Name(String),
    /// `:build`, `//pkg:build`, `pkg:build`, `../lib:build`: a specific package.
    /// `name` is `None` for `//pkg`, meaning "the task with the same name".
    Exact { pkg: String, name: Option<String> },
    /// `//pkg/...:test`: every package under `pkg` that has the task.
    Recursive { pkg: String, name: String },
}

/// Parse a task reference relative to `ctx_pkg` (the package it appears in, or
/// the package containing the working directory for CLI input).
pub fn parse_ref(s: &str, ctx_pkg: &str) -> Result<TaskRef> {
    if s.is_empty() {
        bail!("empty task reference");
    }
    let (path, name) = match s.rfind(':') {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None if s.starts_with("//") || s.starts_with("./") || s.starts_with("../") || s == "..." => (s, None),
        None => return Ok(TaskRef::Name(s.to_string())),
    };
    if let Some(n) = name {
        if n.is_empty() {
            bail!("missing task name in `{s}`");
        }
        validate_name(n)?;
    }

    let (abs, rest) = match path.strip_prefix("//") {
        Some(r) => (true, r),
        None => (false, path),
    };
    let (rest, recursive) = if rest == "..." {
        ("", true)
    } else if let Some(r) = rest.strip_suffix("/...") {
        (r, true)
    } else {
        (rest, false)
    };
    let pkg = if abs { normalize(rest)? } else { normalize(&join(ctx_pkg, rest))? };

    if recursive {
        let Some(name) = name else { bail!("`{s}` needs a task name, e.g. `{s}:test`") };
        return Ok(TaskRef::Recursive { pkg, name: name.to_string() });
    }
    Ok(TaskRef::Exact { pkg, name: name.map(str::to_string) })
}

fn validate_name(n: &str) -> Result<()> {
    if n.contains('/') || n.contains(char::is_whitespace) {
        bail!("invalid task name `{n}`");
    }
    Ok(())
}

pub fn join(base: &str, rel: &str) -> String {
    match (base.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (_, true) => base.to_string(),
        _ => format!("{base}/{rel}"),
    }
}

/// Normalize a workspace-relative path: drop `.` and empty segments, resolve `..`.
pub fn normalize(p: &str) -> Result<String> {
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.pop().is_none() {
                    bail!("path `{p}` escapes the workspace root");
                }
            }
            s => out.push(s),
        }
    }
    Ok(out.join("/"))
}

/// Is `pkg` equal to or nested under `parent`?
pub fn is_under(pkg: &str, parent: &str) -> bool {
    parent.is_empty() || pkg == parent || pkg.strip_prefix(parent).is_some_and(|r| r.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(pkg: &str, name: Option<&str>) -> TaskRef {
        TaskRef::Exact { pkg: pkg.into(), name: name.map(Into::into) }
    }

    #[test]
    fn bare_name() {
        assert_eq!(parse_ref("build", "svc").unwrap(), TaskRef::Name("build".into()));
    }

    #[test]
    fn colon_is_context_package() {
        assert_eq!(parse_ref(":build", "svc/api").unwrap(), exact("svc/api", Some("build")));
    }

    #[test]
    fn absolute() {
        assert_eq!(parse_ref("//libs/auth:build", "svc").unwrap(), exact("libs/auth", Some("build")));
        assert_eq!(parse_ref("//:build", "svc").unwrap(), exact("", Some("build")));
        assert_eq!(parse_ref("//libs/auth", "svc").unwrap(), exact("libs/auth", None));
    }

    #[test]
    fn relative() {
        assert_eq!(parse_ref("api:build", "svc").unwrap(), exact("svc/api", Some("build")));
        assert_eq!(parse_ref("../lib:build", "svc/api").unwrap(), exact("svc/lib", Some("build")));
        assert_eq!(parse_ref("./x", "svc").unwrap(), exact("svc/x", None));
    }

    #[test]
    fn recursive() {
        assert_eq!(parse_ref("//...:test", "svc").unwrap(), TaskRef::Recursive { pkg: "".into(), name: "test".into() });
        assert_eq!(
            parse_ref("//svc/...:test", "").unwrap(),
            TaskRef::Recursive { pkg: "svc".into(), name: "test".into() }
        );
        assert_eq!(
            parse_ref("...:test", "svc").unwrap(),
            TaskRef::Recursive { pkg: "svc".into(), name: "test".into() }
        );
        assert!(parse_ref("//svc/...", "").is_err());
    }

    #[test]
    fn escaping_root_fails() {
        assert!(parse_ref("../x:build", "").is_err());
    }

    #[test]
    fn bad_names() {
        assert!(parse_ref("//a:", "").is_err());
        assert!(parse_ref("//a:b c", "").is_err());
    }

    #[test]
    fn under() {
        assert!(is_under("svc/api", "svc"));
        assert!(is_under("svc", "svc"));
        assert!(!is_under("svcx", "svc"));
        assert!(is_under("anything", ""));
    }

    #[test]
    fn display() {
        assert_eq!(Label::new("", "build").to_string(), "//:build");
        assert_eq!(Label::new("a/b", "t").short(), "a/b:t");
        assert_eq!(Label::new("", "t").short(), "t");
    }
}
