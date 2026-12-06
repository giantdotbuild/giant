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
    Vec::new()
}

/// An existing justfile or Makefile to wrap: (file, tool, recipe names).
fn wrapped(dir: &Path) -> Option<(&'static str, &'static str, Vec<String>)> {
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
    let just = ["justfile", "Justfile", ".justfile"]
        .iter()
        .find_map(|f| read(f))
        .map(|t| ("justfile", "just", just_recipes(&t)));
    let make = || read("Makefile").map(|t| ("Makefile", "make", make_targets(&t)));
    just.or_else(make).filter(|(_, _, names)| !names.is_empty())
}

/// Recipe names from a justfile: unindented `name args...:` lines, skipping
/// settings, aliases, assignments and private recipes (`_name` or `[private]`).
fn just_recipes(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut private = false;
    for l in text.lines() {
        if let Some(attr) = l.strip_prefix('[') {
            private |= attr.contains("private");
            continue;
        }
        let is_private = std::mem::take(&mut private);
        if l.starts_with([' ', '\t', '#'])
            || ["set ", "alias ", "export ", "import ", "mod "].iter().any(|p| l.starts_with(p))
        {
            continue;
        }
        let Some((head, rest)) = l.split_once(':') else { continue };
        if rest.starts_with('=') {
            continue;
        }
        let name = head.split_whitespace().next().unwrap_or_default().trim_start_matches('@');
        let valid = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_');
        if valid && !name.starts_with('_') && !is_private {
            out.push(name.to_string());
        }
    }
    out
}

/// Target names from a Makefile: unindented `name:` rules that aren't
/// special (`.PHONY`), pattern (`%`) or variable assignments.
fn make_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for l in text.lines().filter(|l| !l.starts_with(['\t', ' ', '#', '.'])) {
        let Some((head, rest)) = l.split_once(':') else { continue };
        if rest.starts_with('=') || head.contains(['=', '%', '$']) {
            continue;
        }
        for name in head.split_whitespace() {
            if !out.iter().any(|o| o == name) && !name.contains('/') {
                out.push(name.to_string());
            }
        }
    }
    out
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
    if let Some((file, tool, names)) = wrapped(dir) {
        let _ = writeln!(s, "# From the {file}: `giant <name> [args]` runs `{tool} <name> [args]`.");
        s.push_str("# Move commands in here over time to get caching and parallel deps.\n[task]\n");
        for n in names {
            let _ = writeln!(s, "{n} = \"{tool} {n}\"");
        }
        return s;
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

    #[test]
    fn wraps_justfile() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "").unwrap();
        let just = "set shell := [\"bash\", \"-c\"]\nversion := \"1\"\nalias b := build\n\n# Build it\nbuild:\n    cargo build\n\ndeploy env region=\"eu\": build\n    ./deploy {{env}}\n\n_private:\n    true\n\n@quiet:\n    echo hi\n[private]\nhelper:\n    true\n";
        std::fs::write(tmp.path().join("justfile"), just).unwrap();
        let text = render(tmp.path());
        let cfg = Config::parse(&text).unwrap();
        let names: Vec<_> = cfg.task.keys().cloned().collect();
        assert_eq!(names, ["build", "deploy", "quiet"]);
        assert!(text.contains("deploy = \"just deploy\""), "{text}");
    }

    #[test]
    fn make_target_names() {
        let mk = ".PHONY: all test\nCC = gcc\nall: build test\nbuild: main.o\n\t$(CC) -o app main.o\n%.o: %.c\n\t$(CC) -c $<\ntest:\n\t./app --test\nout/x: y\nFOO := bar\n";
        assert_eq!(make_targets(mk), ["all", "build", "test"]);
    }
}
