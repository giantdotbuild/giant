//! `giant init`: write a starter giant.toml, then add the tasks that
//! discoverers find across the workspace.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result};
use toml_edit::DocumentMut;

use crate::config::{Config, FILE_NAME};
use crate::label;
use crate::relpath::RelPath;
use crate::rules::{BUILTIN_DISCOVERERS, Discovered};
use crate::workspace::{Workspace, is_vcs_root};

struct Guess {
    name: &'static str,
    desc: &'static str,
    run: &'static str,
}

fn guesses(dir: &Path) -> Vec<Guess> {
    let has = |f: &str| dir.join(f).exists();
    let g = |name, desc, run| Guess { name, desc, run };
    // The discoverers add cached tasks per crate, module and package, so the
    // starter only has the rest.
    if has("Cargo.toml") {
        return vec![g("fmt", "Format the code", "cargo fmt")];
    }
    if has("go.mod") {
        return vec![g("lint", "Vet the code", "go vet ./..."), g("fmt", "Format the code", "gofmt -w .")];
    }
    if has("package.json") {
        let install = if has("pnpm-lock.yaml") {
            "pnpm install"
        } else if has("yarn.lock") {
            "yarn install"
        } else if has("bun.lockb") || has("bun.lock") {
            "bun install"
        } else {
            "npm install"
        };
        return vec![g("install", "Install dependencies", install)];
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
        s.push_str("[workspace]\n");
        // What pins the toolchain is an input of everything. Nix locks are left out: they change
        // with anything in the environment, and tasks key on the tools they run.
        let locks: Vec<_> = [
            "rust-toolchain.toml",
            "rust-toolchain",
            ".tool-versions",
            ".nvmrc",
            ".node-version",
            ".python-version",
            ".go-version",
            "mise.toml",
            ".mise.toml",
        ]
        .into_iter()
        .filter(|f| dir.join(f).is_file())
        .map(|f| format!("\"{f}\""))
        .collect();
        if !locks.is_empty() {
            let _ = writeln!(s, "inputs = [{}]", locks.join(", "));
        }
        s.push('\n');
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

/// Create a giant.toml if there is none, then run the discoverers (all of
/// them, or those in `only`) and add the tasks they find that aren't there
/// yet. With `check`, report missing tasks instead of adding them.
pub fn run(dir: &Path, only: &[String], check: bool) -> Result<i32> {
    let path = dir.join(FILE_NAME);
    let created = !path.exists();
    if created {
        if check {
            println!("no {}", path.display());
            return Ok(1);
        }
        std::fs::write(&path, render(dir))?;
        println!("created {}", path.display());
    }
    let ws = Workspace::discover(dir)?;
    if !check && is_vcs_root(&ws.root) && ignore_state_dir(&ws.root)? {
        println!("added .giant/ to .gitignore");
    }
    let rules = ws.rules();
    let mut found = Discovered::new();
    let mut failed = false;
    for reference in discoverers(&ws.settings.discover, only)? {
        let tasks = rules.discover(&reference).unwrap_or_else(|e| {
            eprintln!("warning: {e:#}");
            failed = true;
            Discovered::new()
        });
        for (pkg, tasks) in tasks {
            let into = found.entry(pkg).or_default();
            for (name, entry) in tasks {
                into.entry(name).or_insert(entry);
            }
        }
    }
    // `giant test` at the root runs every package's tests, whatever found them.
    for (name, description) in [("test", "Run every package's tests"), ("lint", "Lint every package")] {
        if found.iter().any(|(pkg, tasks)| !pkg.is_empty() && tasks.contains_key(name)) {
            let entry = serde_json::json!({ "description": description, "deps": [format!("//...:{name}")] });
            found.entry(String::new()).or_default().entry(name.into()).or_insert(entry);
        }
    }
    // Work out every file first, so a bad one leaves nothing half-written.
    let mut writes = Vec::new();
    for (pkg, tasks) in found {
        let pkg = RelPath::default().join(&pkg)?;
        let file = pkg.abs(&ws.root).join(FILE_NAME);
        let context = || format!("adding tasks to {}", file.display());
        let text = read_or_empty(&file).with_context(context)?;
        let (mut doc, added, hidden) = add_tasks(&text, tasks).with_context(context)?;
        // The starter's placeholder goes once discovered tasks take its place.
        if created && file == path && !added.is_empty() {
            let mut d: DocumentMut = doc.parse()?;
            if let Some(t) = d["task"].as_table_like_mut() {
                t.remove("hello");
            }
            doc = d.to_string();
        }
        for name in hidden {
            println!(
                "note: //{pkg}:{name} is a plain command; delete it for the cached one giant init found, or add it to ignore_discovered"
            );
        }
        if added.is_empty() {
            continue;
        }
        Config::parse(&doc).with_context(context)?;
        for name in &added {
            println!("{} //{pkg}:{name}", if check { "missing" } else { "added" });
        }
        writes.push((file, doc));
    }
    let missing = !writes.is_empty();
    if !check {
        for (file, doc) in writes {
            std::fs::write(&file, doc)?;
        }
    }
    let broken = broken_rule_tasks(&ws)?;
    if !check {
        println!("run `giant` to see your tasks");
    } else if missing {
        println!("run `giant init` to add them");
    }
    Ok(i32::from(failed || (check && (missing || broken))))
}

/// Warn about rule tasks whose rule fails, typically because the code they
/// build was moved or deleted. Returns whether there were any.
fn broken_rule_tasks(ws: &Workspace) -> Result<bool> {
    let mut broken = false;
    for pkg in ws.all_packages()? {
        for (name, _) in pkg.tasks.iter().filter(|(_, t)| t.rule.is_some()) {
            let label = label::Label::new(pkg.rel.clone(), name);
            if let Err(e) = ws.task(&label) {
                eprintln!("warning: {label} is broken, delete it if its code is gone: {e:#}");
                broken = true;
            }
        }
    }
    Ok(broken)
}

/// A file's text, or empty if it doesn't exist. Other errors are errors, so a
/// file we can't read is never overwritten.
fn read_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        other => Ok(other?),
    }
}

/// Add `.giant/` to the root `.gitignore` unless it's already there.
fn ignore_state_dir(root: &Path) -> Result<bool> {
    let path = root.join(".gitignore");
    let text = read_or_empty(&path)?;
    if text.lines().any(|l| matches!(l.trim(), ".giant" | ".giant/" | "/.giant" | "/.giant/")) {
        return Ok(false);
    }
    let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    std::fs::write(&path, format!("{text}{sep}.giant/\n"))?;
    Ok(true)
}

/// The discoverers to run: the built-in ones and those from the workspace
/// config, or just the ones named (by their function name).
fn discoverers(configured: &[String], only: &[String]) -> Result<Vec<String>> {
    let all: Vec<String> =
        BUILTIN_DISCOVERERS.iter().map(|s| s.to_string()).chain(configured.iter().cloned()).collect();
    if only.is_empty() {
        return Ok(all);
    }
    let short = |r: &String| r.rsplit(':').next().unwrap_or(r).to_string();
    only.iter()
        .map(|name| {
            all.iter().find(|r| short(r) == *name).cloned().with_context(|| {
                let names: Vec<_> = all.iter().map(short).collect();
                format!("no discoverer `{name}`; there are: {}", names.join(", "))
            })
        })
        .collect()
}

/// Add the tasks not already in a giant.toml, or in its `ignore_discovered`,
/// keeping its comments and layout. Returns the new text, the names added, and
/// the names of plain commands, like a wrapped `make test`, standing where a
/// cached task was found.
fn add_tasks(text: &str, tasks: BTreeMap<String, serde_json::Value>) -> Result<(String, Vec<String>, Vec<String>)> {
    let ignored = Config::parse(text)?.ignore_discovered;
    let mut doc: DocumentMut = text.parse()?;
    let table = doc.entry("task").or_insert_with(|| {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        toml_edit::Item::Table(t)
    });
    let table = table.as_table_mut().context("`task` must be a table")?;
    let (mut added, mut hidden) = (Vec::new(), Vec::new());
    for (name, entry) in tasks {
        if ignored.iter().any(|i| i == "*" || *i == name) {
            continue;
        }
        if let Some(existing) = table.get(&name) {
            if existing.is_str() && entry.get("rule").is_some() {
                hidden.push(name);
            }
            continue;
        }
        let item = match entry {
            serde_json::Value::String(run) => toml_edit::value(run),
            other => {
                let mut t = toml_edit::ser::to_document(&other)?.as_table().clone();
                let rank = |k: &toml_edit::Key| ["rule", "description"].iter().position(|f| *f == k.get()).unwrap_or(2);
                t.sort_values_by(|a, _, b, _| rank(a).cmp(&rank(b)));
                toml_edit::Item::Table(t)
            }
        };
        table.insert(&name, item);
        added.push(name);
    }
    Ok((doc.to_string(), added, hidden))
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
        assert!(text.contains("cargo fmt") && !text.contains("cargo test"));
        assert_eq!(Config::parse(&text).unwrap().task.len(), 1);
    }

    #[test]
    fn toolchain_locks_are_workspace_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        for f in ["devenv.lock", "flake.lock", ".nvmrc", ".python-version", "mise.toml"] {
            std::fs::write(tmp.path().join(f), "").unwrap();
        }
        let cfg = Config::parse(&render(tmp.path())).unwrap();
        assert_eq!(cfg.workspace.unwrap().inputs, [".nvmrc", ".python-version", "mise.toml"]);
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
    fn add_tasks_skips_existing_and_ignored() {
        let tasks: BTreeMap<_, _> =
            ["a", "b", "c"].map(|n| (n.to_string(), serde_json::json!(format!("echo {n}")))).into();
        let (text, added, _) = add_tasks("ignore_discovered = [\"b\"]\n[task]\na = \"mine\"\n", tasks.clone()).unwrap();
        assert_eq!(added, ["c"]);
        assert_eq!(text, "ignore_discovered = [\"b\"]\n[task]\na = \"mine\"\nc = \"echo c\"\n");
        assert!(add_tasks("ignore_discovered = [\"*\"]\n", tasks).unwrap().1.is_empty());
    }

    #[test]
    fn add_tasks_names_plain_commands_hiding_cached_tasks() {
        let cached = serde_json::json!({"rule": "python_tool", "tool": "pytest"});
        let tasks: BTreeMap<_, _> = [("test".to_string(), cached.clone()), ("lint".to_string(), cached)].into();
        let text = "[task]\ntest = \"make test\"\n[task.lint]\nrun = \"ruff check\"\n";
        let (_, added, hidden) = add_tasks(text, tasks.clone()).unwrap();
        assert!(added.is_empty());
        assert_eq!(hidden, ["test"]);
        assert!(
            add_tasks("ignore_discovered = [\"test\"]\n[task]\ntest = \"make test\"\n", tasks).unwrap().2.is_empty()
        );
    }

    #[test]
    fn state_dir_is_ignored_once() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".gitignore"), "/target").unwrap();
        assert!(ignore_state_dir(tmp.path()).unwrap());
        assert!(!ignore_state_dir(tmp.path()).unwrap());
        assert_eq!(std::fs::read_to_string(tmp.path().join(".gitignore")).unwrap(), "/target\n.giant/\n");
    }

    #[test]
    fn make_target_names() {
        let mk = ".PHONY: all test\nCC = gcc\nall: build test\nbuild: main.o\n\t$(CC) -o app main.o\n%.o: %.c\n\t$(CC) -c $<\ntest:\n\t./app --test\nout/x: y\nFOO := bar\n";
        assert_eq!(make_targets(mk), ["all", "build", "test"]);
    }
}
