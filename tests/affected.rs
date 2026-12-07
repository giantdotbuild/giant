//! `giant affected` against real repositories.

use std::fs;
use std::path::Path;
use std::process::Command;

fn sh(dir: &Path, cmd: &str) {
    let out = Command::new("sh").args(["-c", cmd]).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{cmd}: {}", String::from_utf8_lossy(&out.stderr));
}

fn have(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success())
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn setup(root: &Path) {
    write(root, "giant.toml", "[workspace]\n");
    write(root, "lib/giant.toml", "[task.build]\nrun = 'true'\ninputs = ['src/**']\n[task.test]\nrun = 'true'\n");
    write(root, "lib/src/lib.rs", "");
    write(root, "app/giant.toml", "[task.build]\nrun = 'true'\ndeps = ['//lib']\n[task.test]\nrun = 'true'\n");
    write(root, "docs/giant.toml", "[task]\ntest = 'true'\n");
}

fn affected(root: &Path, args: &[&str]) -> Vec<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_giant"))
        .arg("affected")
        .args(args)
        .current_dir(root)
        .env("GIANT_CACHE_DIR", root.join(".cache"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect()
}

#[test]
fn git_working_copy_changes() {
    if !have("git") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    write(root, ".gitignore", ".cache/\n.giant/\n");
    sh(root, "git init -q -b main && git add -A && git -c user.name=t -c user.email=t@t commit -qm init");

    assert!(affected(root, &["--since", "main"]).is_empty());
    write(root, "lib/src/lib.rs", "// changed");
    assert_eq!(affected(root, &["--since", "main"]), ["//app:build", "//lib:build", "//lib:test"]);
    assert_eq!(affected(root, &["--since", "main", "test"]), ["//lib:test"]);
    // Untracked files count.
    write(root, "docs/new.md", "");
    assert!(affected(root, &["--since", "main"]).contains(&"//docs:test".to_string()));
}

#[test]
fn jj_changes() {
    if !have("jj") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    setup(root);
    write(root, ".gitignore", ".cache/\n.giant/\n");
    sh(
        root,
        "jj git init -q 2>/dev/null || jj git init; jj --config user.name=t --config user.email=t@t commit -m init -q 2>/dev/null || jj --config user.name=t --config user.email=t@t commit -m init",
    );
    write(root, "app/main.rs", "");
    assert_eq!(affected(root, &["--since", "@-"]), ["//app:build", "//app:test"]);
}

#[test]
fn outside_a_repository() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("giant.toml"), "[workspace]\n[task]\nt = 'true'\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_giant"))
        .args(["affected", "--since", "main"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "error: `affected` needs a jj or git repository to find changed files\n"
    );
}
