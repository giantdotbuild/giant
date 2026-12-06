//! `giant init`: write a starter giant.toml with tasks guessed from the project.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Result, bail};

use crate::config::FILE_NAME;
use crate::workspace::is_vcs_root;

struct Guess {
    name: &'static str,
    desc: &'static str,
    run: &'static str,
}

fn guesses(dir: &Path) -> Vec<Guess> {
    let has = |f: &str| dir.join(f).exists();
    let g = |name, desc, run| Guess { name, desc, run };
    if has("Cargo.toml") {
        return vec![
            g("build", "Build the project", "cargo build"),
            g("test", "Run the tests", "cargo test"),
            g("lint", "Lint with clippy", "cargo clippy --all-targets"),
            g("fmt", "Format the code", "cargo fmt"),
        ];
    }
    if has("go.mod") {
        return vec![
            g("build", "Build all packages", "go build ./..."),
            g("test", "Run the tests", "go test ./..."),
            g("lint", "Vet the code", "go vet ./..."),
            g("fmt", "Format the code", "gofmt -w ."),
        ];
    }
    if has("package.json") {
        let (install, build, test) = if has("pnpm-lock.yaml") {
            ("pnpm install", "pnpm run build", "pnpm test")
        } else if has("yarn.lock") {
            ("yarn install", "yarn build", "yarn test")
        } else if has("bun.lockb") || has("bun.lock") {
            ("bun install", "bun run build", "bun test")
        } else {
            ("npm install", "npm run build", "npm test")
        };
        return vec![
            g("install", "Install dependencies", install),
            g("build", "Build", build),
            g("test", "Run the tests", test),
        ];
    }
    if has("pyproject.toml") {
        return vec![g("test", "Run the tests", "pytest")];
    }
    if has("Makefile") {
        return vec![g("build", "Build with make", "make"), g("test", "Run make test", "make test")];
    }
    Vec::new()
}

/// Is there a giant.toml above `dir`, within the same repository?
fn inside_workspace(dir: &Path) -> bool {
    if is_vcs_root(dir) {
        return false;
    }
    for d in dir.ancestors().skip(1) {
        if d.join(FILE_NAME).is_file() {
            return true;
        }
        if is_vcs_root(d) {
            return false;
        }
    }
    false
}

pub fn render(dir: &Path) -> String {
    let mut s = String::new();
    if !inside_workspace(dir) {
        s.push_str("[workspace]\n\n");
    }
    let tasks = guesses(dir);
    if tasks.is_empty() {
        s.push_str("[task]\nhello = \"echo hello from giant\"\n");
    }
    for (i, t) in tasks.iter().enumerate() {
        if i > 0 {
            s.push('\n');
        }
        let _ = write!(s, "[task.{}]\ndescription = \"{}\"\nrun = \"{}\"\n", t.name, t.desc, t.run);
    }
    s.push_str(
        r#"
# Declare inputs (and outputs) to make a task cached: it only runs again
# when something it reads changes, and outputs are restored from the cache.
#
# [task.dist]
# run = "tar czf dist.tgz src"
# inputs = ["src/**"]
# outputs = ["dist.tgz"]
"#,
    );
    s
}

pub fn run(dir: &Path) -> Result<i32> {
    let path = dir.join(FILE_NAME);
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    std::fs::write(&path, render(dir))?;
    println!("created {}\nrun `giant` to see your tasks", path.display());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn rust_project() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
        let text = render(tmp.path());
        assert!(text.contains("cargo test"));
        let cfg = Config::parse(&text).unwrap();
        assert_eq!(cfg.task.len(), 4);
    }

    #[test]
    fn empty_dir_gets_hello() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::parse(&render(tmp.path())).unwrap();
        assert!(cfg.workspace.is_some());
        assert!(cfg.task.contains_key("hello"));
    }

    #[test]
    fn nested_package_has_no_workspace_table() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(tmp.path().join(FILE_NAME), "[workspace]\n").unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        assert!(!render(&sub).contains("[workspace]"));
    }
}
