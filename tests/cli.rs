//! End-to-end tests driving the `giant` binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Project {
    _dir: tempfile::TempDir,
    // Resolved, since giant resolves it too (on macOS /var is a link to /private/var).
    root: PathBuf,
    cache: PathBuf,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Project {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cache = root.join(".test-cache");
        let p = Project { _dir: dir, root, cache };
        for (rel, text) in files {
            p.write(rel, text);
        }
        p
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.root().join(rel)).unwrap()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_giant"));
        // Tests tell whether a task ran by its output, so print all of it.
        c.arg("--stream")
            .args(args)
            .current_dir(self.root())
            .env("GIANT_CACHE_DIR", &self.cache)
            .env("NO_COLOR", "1")
            .env_remove("GIANT_REMOTE_CACHE")
            .env_remove("CI");
        c
    }

    fn run(&self, args: &[&str]) -> Run {
        Run::from(self.cmd(args).output().unwrap())
    }
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl From<Output> for Run {
    fn from(o: Output) -> Run {
        Run {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }
}

impl Run {
    #[track_caller]
    fn ok(self) -> Run {
        assert_eq!(self.code, 0, "stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        self
    }

    fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

#[test]
fn runs_a_task_with_args() {
    let p = Project::new(&[(
        "giant.toml",
        r#"
        [task]
        hello = "echo hello $1"

        [task.greet]
        args = ["name", "punct=!"]
        run = "echo Hi {{name}}{{punct}}"
        "#,
    )]);
    assert_eq!(p.run(&["hello", "world"]).ok().stdout, "hello world\n");
    assert_eq!(p.run(&["greet", "Ada Lovelace"]).ok().stdout, "Hi Ada Lovelace!\n");
    assert_eq!(p.run(&["greet", "Bo", "?"]).ok().stdout, "Hi Bo?\n");
    let r = p.run(&["greet"]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("missing argument `name`"), "{}", r.stderr);
}

#[test]
fn several_tasks_run_in_order() {
    let p = Project::new(&[("giant.toml", "[task]\na = 'echo a >> log'\nb = 'echo b >> log'\nc = 'echo c >> log'\n")]);
    p.run(&["c", "a", "b"]).ok();
    assert_eq!(p.read("log"), "c\na\nb\n");
}

#[test]
fn bare_invocation_lists_tasks() {
    let p = Project::new(&[(
        "giant.toml",
        "[task.build]\nrun='x'\ndescription='Build it'\n[task._internal]\nrun='y'\n[task.deploy]\nrun='z'\nargs=['env']\n[task.all]\ndeps=['build', 'deploy']\n",
    )]);
    let out = p.run(&[]).ok().stdout;
    assert!(out.contains("build") && out.contains("Build it"), "{out}");
    assert!(out.contains("deploy <env>  z"), "{out}");
    assert!(out.contains("→ build deploy"), "{out}");
    assert!(!out.contains("giant why"), "no hint when piped: {out}");
    assert!(!out.contains("_internal"), "{out}");
}

#[test]
fn unknown_task_suggests() {
    let p = Project::new(&[("giant.toml", "[task]\nbuild = 'x'\n")]);
    let r = p.run(&["biuld"]);
    assert_eq!(r.code, 2);
    assert!(r.stderr.contains("did you mean `build`"), "{}", r.stderr);
}

const CACHED: &str = r#"
[task.gen]
run = "mkdir -p out && cat src/*.txt > out/all.txt && echo ran-gen"
inputs = ["src/*.txt"]
outputs = ["out/all.txt"]

[task.count]
run = "wc -l < out/all.txt | tr -d ' ' > out/count.txt && echo ran-count"
deps = ["gen"]
inputs = []
outputs = ["out/count.txt"]
"#;

#[test]
fn caches_and_restores_outputs() {
    let p = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    let r = p.run(&["count"]).ok();
    assert!(r.stdout.contains("ran-gen") && r.stdout.contains("ran-count"), "{}", r.all());

    let r = p.run(&["count"]).ok();
    assert!(!r.stdout.contains("ran-"), "{}", r.all());
    assert!(r.stderr.contains("up to date"), "{}", r.all());

    // Deleted outputs come back from the cache without running anything.
    fs::remove_dir_all(p.root().join("out")).unwrap();
    let r = p.run(&["count"]).ok();
    assert!(!r.stdout.contains("ran-"), "{}", r.all());
    assert!(r.stderr.contains("cached"), "{}", r.all());
    assert_eq!(p.read("out/count.txt"), "1\n");

    p.write("src/b.txt", "b\n");
    let r = p.run(&["count"]).ok();
    assert!(r.stdout.contains("ran-gen") && r.stdout.contains("ran-count"), "{}", r.all());
    assert!(r.stderr.contains("file src/b.txt added"), "{}", r.all());
    assert_eq!(p.read("out/count.txt"), "2\n");

    // Back to the old inputs: both are cache hits again.
    fs::remove_file(p.root().join("src/b.txt")).unwrap();
    let r = p.run(&["count"]).ok();
    assert!(!r.stdout.contains("ran-"), "{}", r.all());
    assert_eq!(p.read("out/count.txt"), "1\n");

    let r = p.run(&["--force", "count"]).ok();
    assert!(r.stdout.contains("ran-gen") && r.stdout.contains("ran-count"), "{}", r.all());
}

#[test]
fn early_cutoff_when_outputs_are_identical() {
    let p = Project::new(&[
        (
            "giant.toml",
            r#"
            [task.norm]
            run = "mkdir -p out && tr -d ' ' < in.txt > out/norm.txt && echo ran-norm"
            inputs = ["in.txt"]
            outputs = ["out/norm.txt"]

            [task.use]
            run = "cp out/norm.txt out/used.txt && echo ran-use"
            deps = ["norm"]
            inputs = []
            outputs = ["out/used.txt"]
            "#,
        ),
        ("in.txt", "a b\n"),
    ]);
    p.run(&["use"]).ok();
    p.write("in.txt", "a  b\n");
    let r = p.run(&["use"]).ok();
    assert!(r.stdout.contains("ran-norm"), "{}", r.all());
    assert!(!r.stdout.contains("ran-use"), "{}", r.all());
}

#[test]
fn cache_is_shared_across_checkouts() {
    let a = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    a.run(&["count"]).ok();
    let b = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    let r = b.cmd(&["count"]).env("GIANT_CACHE_DIR", &a.cache).output().unwrap();
    let r = Run::from(r).ok();
    assert!(!r.stdout.contains("ran-"), "{}", r.all());
    assert_eq!(b.read("out/count.txt"), "1\n");
}

#[test]
fn failure_skips_dependents_and_sets_exit_code() {
    let p = Project::new(&[(
        "giant.toml",
        r#"
        [task]
        bad = "exit 7"
        slow = "sleep 0.3; echo slow-done"
        [task.after]
        run = "echo should-not-run"
        deps = ["bad", "slow"]
        "#,
    )]);
    let r = p.run(&["after"]);
    assert_eq!(r.code, 7, "{}", r.all());
    assert!(!r.stdout.contains("should-not-run"), "{}", r.all());
    assert!(r.stdout.contains("slow-done"), "running tasks finish: {}", r.all());
    assert!(r.stderr.contains("skipped"), "{}", r.all());
}

#[test]
fn env_inputs_affect_the_key() {
    let p = Project::new(&[(
        "giant.toml",
        "[task.t]\nrun = 'echo tag=$TAG > out.txt; echo ran'\ninputs = ['$TAG']\noutputs = ['out.txt']\n",
    )]);
    let run = |tag: &str| Run::from(p.cmd(&["t"]).env("TAG", tag).output().unwrap()).ok();
    assert!(run("1").stdout.contains("ran"));
    assert!(!run("1").stdout.contains("ran"));
    let r = run("2");
    assert!(r.stdout.contains("ran"));
    assert!(r.stderr.contains("$TAG changed"), "{}", r.all());
}

#[test]
fn env_input_patterns_match_every_variable_with_the_prefix() {
    let p = Project::new(&[("giant.toml", "[task.t]\nrun = 'echo ran'\ninputs = ['$CC_*']\n")]);
    let run = |vars: &[(&str, &str)]| {
        let mut cmd = p.cmd(&["t"]);
        cmd.env_remove("CC_a").env_remove("CC_b");
        Run::from(cmd.envs(vars.iter().copied()).output().unwrap()).ok()
    };
    assert!(run(&[("CC_a", "1")]).stdout.contains("ran"));
    assert!(!run(&[("CC_a", "1"), ("CCX", "1")]).stdout.contains("ran"), "unrelated variables don't count");
    let r = run(&[("CC_a", "2")]);
    assert!(r.stderr.contains("$CC_a changed"), "{}", r.all());
    assert!(run(&[("CC_a", "2"), ("CC_b", "1")]).stdout.contains("ran"), "a new match counts");
}

#[test]
fn tasks_key_on_the_tools_they_run() {
    let p = Project::new(&[
        (
            "giant.toml",
            "[task.t]\nrun = 'echo ran'\ninputs = []\ntools = ['fake', 'other -V', 'nowhere']\n\
             [task.u]\nrun = 'echo ran'\ninputs = []\n",
        ),
        ("bin/fake", "#!/bin/sh\n[ \"$1\" = --version ] && cat fake-version\n"),
        ("bin/other", "#!/bin/sh\n[ \"$1\" = -V ] && echo other 1\n"),
        ("fake-version", "fake 1\n"),
    ]);
    for f in ["bin/fake", "bin/other"] {
        Command::new("chmod").arg("+x").arg(p.root().join(f)).status().unwrap();
    }
    let path = format!("{}:{}", p.root().join("bin").display(), std::env::var("PATH").unwrap());
    let run = |task: &str| Run::from(p.cmd(&[task]).env("PATH", &path).output().unwrap()).ok();
    assert!(run("t").stdout.contains("ran"));
    assert!(!run("t").stdout.contains("ran"), "the same tools are a hit");
    run("u");
    p.write("fake-version", "fake 2\n");
    let r = run("t");
    assert!(r.stderr.contains("tool fake changed"), "{}", r.all());
    assert!(!run("u").stdout.contains("ran"), "a task without tools doesn't look at them");
}

#[test]
fn depfile_narrows_inputs() {
    // The "compiler" reads only the files listed in main.list.
    let p = Project::new(&[
        (
            "giant.toml",
            r#"
            [task.build]
            run = "cat $(cat main.list) > out.txt && printf 'out.txt: %s\n' \"$(cat main.list | tr '\n' ' ')\" > out.d && echo ran"
            inputs = ["main.list", "*.h"]
            outputs = ["out.txt"]
            depfile = "out.d"
            "#,
        ),
        ("main.list", "a.h\nmain.list\n"),
        ("a.h", "a\n"),
        ("b.h", "b\n"),
    ]);
    assert!(p.run(&["build"]).ok().stdout.contains("ran"));
    // b.h isn't read: changing it is a narrowed cache hit.
    p.write("b.h", "b changed\n");
    assert!(!p.run(&["build"]).ok().stdout.contains("ran"));
    // a.h is read: rerun.
    p.write("a.h", "a changed\n");
    assert!(p.run(&["build"]).ok().stdout.contains("ran"));
    // A new file might be picked up (search paths): rerun.
    p.write("c.h", "c\n");
    assert!(p.run(&["build"]).ok().stdout.contains("ran"));
}

#[test]
fn packages_and_recursive_patterns() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task.all]\ndeps = ['//...:test']\n"),
        ("a/giant.toml", "[task]\ntest = 'echo test-a'\n"),
        ("b/c/giant.toml", "[task]\ntest = 'echo test-c'\nbuild = 'echo build-c'\n"),
    ]);
    let r = p.run(&["//...:test"]).ok();
    assert!(r.stdout.contains("test-a") && r.stdout.contains("test-c"), "{}", r.all());

    // From inside a package, bare names resolve there first.
    let r = Run::from(p.cmd(&["build"]).current_dir(p.root().join("b/c")).output().unwrap()).ok();
    assert_eq!(r.stdout, "build-c\n");
    let r = Run::from(p.cmd(&["-C", "b/c", "build"]).output().unwrap()).ok();
    assert_eq!(r.stdout, "build-c\n");
}

#[test]
fn why_explains() {
    let p = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    p.run(&["count"]).ok();
    assert!(p.run(&["why", "count"]).ok().stdout.contains("count: cache hit"));
    p.write("src/a.txt", "changed\n");
    let out = p.run(&["why", "count"]).ok().stdout;
    assert!(out.contains("gen: will run") && out.contains("file src/a.txt changed"), "{out}");
    assert!(out.contains("dependency gen will rerun"), "{out}");
}

#[test]
fn log_replays_last_output() {
    let p = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    p.run(&["count"]).ok();
    // It starts with what ran.
    let log = p.run(&["log", "gen"]).ok().stdout;
    assert_eq!(log, "$ mkdir -p out && cat src/*.txt > out/all.txt && echo ran-gen\nran-gen\n");
}

#[test]
fn events_stream() {
    let p = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    p.run(&["--events", "events.jsonl", "count"]).ok();
    let kinds: Vec<String> = p
        .read("events.jsonl")
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds.first().map(String::as_str), Some("build_started"));
    assert_eq!(kinds.last().map(String::as_str), Some("build_finished"));
    assert!(kinds.iter().any(|k| k == "cache_miss"));
    assert_eq!(kinds.iter().filter(|k| *k == "task_finished").count(), 2);
}

#[test]
fn dry_run_prints_plan() {
    let p = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    let out = p.run(&["-n", "count"]).ok().stdout;
    assert!(out.contains("gen (will run)") && out.contains("count (will run)"), "{out}");
    assert!(!p.root().join("out").exists());
    // It says what a run would do: a hit, or a rerun of a changed task and what
    // depends on it.
    p.run(&["count"]).ok();
    let out = p.run(&["-n", "count"]).ok().stdout;
    assert!(out.contains("gen (cache hit)") && out.contains("count (cache hit)"), "{out}");
    p.write("src/a.txt", "changed\n");
    let out = p.run(&["-n", "count"]).ok().stdout;
    assert!(out.contains("gen (will run)") && out.contains("count (will run)"), "{out}");
}

#[test]
fn init_creates_config() {
    let p = Project::new(&[("package.json", r#"{"scripts": {"test": "vitest"}}"#)]);
    p.run(&["init"]).ok();
    // The starter installs; the root package's test is the node discoverer's, cached.
    let toml = p.read("giant.toml");
    assert!(toml.contains("npm install") && toml.contains("[task.test]\nrule = \"node_script\""), "{toml}");
    p.run(&["init"]).ok();
}

#[test]
fn init_adds_discovered_tasks_and_keeps_existing() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("web/package.json", r#"{"scripts": {"dev": "vite", "build:prod": "vite build"}}"#),
        ("web/giant.toml", "# keep me\n[task]\ndev = \"echo mine\"\n"),
    ]);
    let out = p.run(&["init", "--check"]);
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(out.stdout.contains("missing //web:build-prod"), "{}", out.all());
    assert!(!p.read("web/giant.toml").contains("build-prod"));

    assert!(p.run(&["init"]).ok().stdout.contains("added //web:build-prod"));
    assert_eq!(
        p.read("web/giant.toml"),
        "# keep me\n[task]\ndev = \"echo mine\"\nbuild-prod = \"npm run build:prod\"\n"
    );
    p.run(&["init", "--check"]).ok();
}

#[test]
fn node_scripts_use_the_nearest_lock_file() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("yarn.lock", ""),
        ("web/package.json", r#"{"scripts": {"dev": "vite"}}"#),
        ("web/bun.lock", ""),
        ("apps/admin/package.json", r#"{"scripts": {"dev": "vite"}}"#),
        ("apps/legacy/package.json", r#"{"scripts": {"dev": "vite"}}"#),
        ("apps/legacy/package-lock.json", "{}"),
        ("apps/bom/package.json", "\u{feff}{\"scripts\": {\"dev\": \"vite\"}}"),
    ]);
    p.run(&["init"]).ok();
    assert!(p.read("web/giant.toml").contains("dev = \"bun run dev\""), "{}", p.read("web/giant.toml"));
    assert!(p.read("apps/admin/giant.toml").contains("dev = \"yarn dev\""), "{}", p.read("apps/admin/giant.toml"));
    assert!(p.read("apps/legacy/giant.toml").contains("dev = \"npm run dev\""));
    assert!(p.read("apps/bom/giant.toml").contains("dev = \"yarn dev\""), "a byte order mark is skipped");
}

#[test]
fn init_discovers_go_binaries() {
    let p = Project::new(&[
        ("go.mod", "module example.com/m\n"),
        (
            "fake/go",
            "#!/bin/sh\ncase \"$*\" in *'-C tool '*) echo \"{\\\"Dir\\\": \\\"$PWD/tool\\\", \\\"ImportPath\\\": \\\"example.com/tool\\\", \\\"Name\\\": \\\"main\\\"}\"; exit;; esac\n\
             echo \"{\\\"Dir\\\": \\\"$PWD/cmd/api\\\", \\\"ImportPath\\\": \\\"example.com/m/cmd/api\\\", \\\"Name\\\": \\\"main\\\"}\"\necho \"{\\\"Dir\\\": \\\"$PWD\\\", \\\"ImportPath\\\": \\\"example.com/m\\\", \\\"Name\\\": \\\"m\\\"}\"\n",
        ),
        ("cmd/api/main.go", "package main\n"),
        // A module with one package, which go list prints as a single object.
        ("tool/go.mod", "module example.com/tool\n"),
        ("tool/main.go", "package main\n"),
    ]);
    let go = p.root().join("fake/go");
    fs::set_permissions(&go, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", p.root().join("fake").display(), std::env::var("PATH").unwrap());
    let out = Run::from(p.cmd(&["init", "go"]).env("PATH", &path).output().unwrap()).ok();
    assert!(out.stdout.contains("added //cmd/api:api") && out.stdout.contains("added //tool:tool"), "{}", out.all());
    assert_eq!(p.read("cmd/api/giant.toml"), "[task.api]\nrule = \"go_binary\"\n");

    // An image copying the binary depends on it; copies between stages don't count.
    p.write("cmd/api/Dockerfile", "FROM scratch\nCOPY --from=build /x /x\nCOPY bin/api /api\n");
    let out = Run::from(p.cmd(&["init", "docker"]).env("PATH", &path).output().unwrap()).ok();
    assert!(out.stdout.contains("added //cmd/api:image"), "{}", out.all());
    let toml = p.read("cmd/api/giant.toml");
    assert!(toml.contains("rule = \"container_image\"") && toml.contains("deps = [\"//cmd/api:api\"]"), "{toml}");
}

/// A PATH with only `dir` and a shell, whatever this machine has installed.
fn only_on_path(p: &Project, dir: &str) -> String {
    let shell = p.root().join("shell");
    if !shell.exists() {
        let sh = Command::new("sh").args(["-c", "command -v sh"]).output().unwrap();
        fs::create_dir(&shell).unwrap();
        std::os::unix::fs::symlink(String::from_utf8(sh.stdout).unwrap().trim(), shell.join("sh")).unwrap();
    }
    format!("{}:{}", p.root().join(dir).display(), shell.display())
}

#[test]
fn images_build_with_docker_podman_or_buildah() {
    let fake = "#!/bin/sh\necho \"${0##*/} $*\" >> \"$GIANT_ROOT/calls\"\n";
    let p = Project::new(&[
        (
            "giant.toml",
            "[workspace]\n[task.image]\nrule = \"container_image\"\nimage = \"api\"\n\n\
             [task.image-ci]\nrule = \"container_image\"\ndockerfile = \"Dockerfile.ci\"\ntool = \"docker buildx\"\n",
        ),
        ("only/podman", fake),
        ("both/podman", fake),
        ("both/docker", fake),
    ]);
    for f in ["only/podman", "both/podman", "both/docker"] {
        fs::set_permissions(p.root().join(f), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let calls = || fs::read_to_string(p.root().join("calls")).unwrap_or_default();
    let path = |dir: &str| only_on_path(&p, dir);
    Run::from(p.cmd(&["image"]).env("PATH", path("only")).output().unwrap()).ok();
    assert_eq!(calls(), "podman build -f Dockerfile -t api .\n");
    fs::remove_file(p.root().join("calls")).unwrap();
    // docker comes first when there's a choice, and `tool` picks one outright.
    Run::from(p.cmd(&["-j1", "image", "image-ci"]).env("PATH", path("both")).output().unwrap()).ok();
    assert_eq!(calls(), "docker build -f Dockerfile -t api .\ndocker buildx build -f Dockerfile.ci -t image-ci .\n");
}

#[test]
fn init_runs_custom_discoverers() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\ndiscover = [\"//tools/d.star:helm\", \"//tools/d.star:broken\"]\n"),
        (
            "tools/d.star",
            "def helm(ctx):\n    return {c.removesuffix('/Chart.yaml'): {'deploy': 'helm upgrade --install x .'} for c in ctx.glob(['**/Chart.yaml'])}\n\ndef broken(ctx):\n    fail('boom')\n",
        ),
        ("charts/api/Chart.yaml", "name: api\n"),
    ]);
    let out = p.run(&["init"]);
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(out.stderr.contains("boom"), "{}", out.all());
    assert!(p.read("charts/api/giant.toml").contains("deploy = \"helm upgrade --install x .\""));

    p.run(&["init", "helm"]).ok();
    // A bad entry fails before any file is written.
    p.write(
        "tools/d.star",
        "def helm(ctx):\n    return {'charts/a': {'x': 'echo'}, 'charts/b': {'bad name': 'echo'}}\n",
    );
    p.write("charts/a/Chart.yaml", "");
    p.write("charts/b/Chart.yaml", "");
    assert_ne!(p.run(&["init", "helm"]).code, 0);
    assert!(!p.root().join("charts/a/giant.toml").exists());
    let out = p.run(&["init", "nope"]);
    assert_eq!(out.code, 2);
    assert!(
        out.stderr.contains("there are: cargo, go, node, python, gradle, cmake, meson, docker, nix, helm, broken"),
        "{}",
        out.all()
    );
}

#[test]
fn query_and_graph() {
    let p = Project::new(&[("giant.toml", CACHED)]);
    assert_eq!(p.run(&["query", "deps(count)"]).ok().stdout, "//:count\n//:gen\n");
    assert_eq!(p.run(&["graph", "count"]).ok().stdout, "count\n└── gen\n");
}

#[test]
fn rule_command_results_stay_with_their_checkout() {
    let files = [
        ("giant.toml", "[workspace]\n[task.where]\nrule = '//r.star:where'\n"),
        ("r.star", "def where(ctx):\n    return task(run = 'echo at:' + ctx.run(['pwd']).strip())\n"),
    ];
    let a = Project::new(&files);
    a.run(&["where"]).ok();
    let b = Project::new(&files);
    let out = Run::from(b.cmd(&["where"]).env("GIANT_CACHE_DIR", &a.cache).output().unwrap()).ok();
    assert!(out.stdout.contains(&format!("at:{}", b.root().display())), "{}", out.all());
}

#[test]
fn rule_commands_can_run_elsewhere() {
    let rule = "def where(ctx):\n    return task(run = 'echo ' + ctx.run(['pwd'], dir = '//').strip() + ' ' + ctx.run(['pwd']).strip())\n";
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("sub/giant.toml", "[task.where]\nrule = '//r.star:where'\n"),
        ("r.star", rule),
    ]);
    let root = p.root().canonicalize().unwrap();
    let out = p.run(&["//sub:where"]).ok();
    assert!(out.stdout.contains(&format!("{} {}/sub", root.display(), root.display())), "{}", out.all());
}

#[test]
fn rule_backed_task() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        (
            "rules/concat.star",
            r#"
def concat(ctx):
    srcs = ctx.glob(["parts/*.txt"])
    return task(
        run = "cat {} > {}".format(" ".join(srcs), ctx.attrs["out"]),
        inputs = srcs,
        outputs = [ctx.attrs["out"]],
    )
"#,
        ),
        ("doc/giant.toml", "[task.book]\nrule = '//rules/concat.star:concat'\nout = 'book.txt'\n"),
        ("doc/parts/1.txt", "one\n"),
        ("doc/parts/2.txt", "two\n"),
    ]);
    p.run(&["//doc:book"]).ok();
    assert_eq!(p.read("doc/book.txt"), "one\ntwo\n");
    assert!(p.run(&["//doc:book"]).ok().stderr.contains("up to date"));
    p.write("doc/parts/3.txt", "three\n");
    p.run(&["//doc:book"]).ok();
    assert_eq!(p.read("doc/book.txt"), "one\ntwo\nthree\n");
}

struct Server(std::process::Child, String);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(dir: &Path, token: Option<&str>) -> Server {
    use std::io::BufRead;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_giant"));
    cmd.args(["cache", "serve", "--addr", "127.0.0.1:0", "--dir"]).arg(dir).stderr(std::process::Stdio::piped());
    match token {
        Some(t) => cmd.env("GIANT_CACHE_TOKEN", t).env("GIANT_CACHE_READ_TOKEN", "reader"),
        None => cmd.env_remove("GIANT_CACHE_TOKEN"),
    };
    let mut child = cmd.spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stderr.take().unwrap()).read_line(&mut line).unwrap();
    let url = line.trim().rsplit(' ').next().unwrap().to_string();
    assert!(url.starts_with("http://127.0.0.1:"), "{line}");
    Server(child, url)
}

#[test]
fn remote_cache_shares_between_machines() {
    let remote = tempfile::tempdir().unwrap();
    // The server creates its directory.
    let server = serve(&remote.path().join("new/dir"), Some("s3cret"));
    let remote_cmd = |p: &Project, token: &str| {
        let mut c = p.cmd(&["count"]);
        c.env("GIANT_REMOTE_CACHE", &server.1).env("GIANT_CACHE_TOKEN", token);
        c
    };
    let with_remote = |p: &Project, token: &str| Run::from(remote_cmd(p, token).output().unwrap()).ok();

    // Wrong token: the build still works, the upload is refused with a warning.
    let a = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    let r = with_remote(&a, "wrong");
    assert!(r.stderr.contains("remote cache upload failed"), "{}", r.all());

    let a = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    assert!(with_remote(&a, "s3cret").stdout.contains("ran-gen"));
    // A fresh checkout with an empty local cache gets everything from the remote.
    let b = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    let r = with_remote(&b, "s3cret");
    assert!(!r.stdout.contains("ran-"), "{}", r.all());
    assert_eq!(b.read("out/count.txt"), "1\n");

    // Blobs travel compressed. Caches from before that still restore.
    let blobs = files_under(&remote.path().join("new/dir/cas"));
    assert!(!blobs.is_empty() && blobs.iter().all(|p| p.extension().is_some_and(|e| e == "zst")), "{blobs:?}");
    for blob in blobs {
        let plain = zstd::decode_all(fs::File::open(&blob).unwrap()).unwrap();
        fs::write(blob.with_extension(""), plain).unwrap();
        fs::remove_file(blob).unwrap();
    }
    let old = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    let r = with_remote(&old, "s3cret");
    assert!(!r.stdout.contains("ran-"), "{}", r.all());
    assert_eq!(old.read("out/count.txt"), "1\n");

    // The read-only token gets hits but can't upload; GIANT_CACHE_UPLOAD=0 stops it trying.
    let c = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    assert!(!with_remote(&c, "reader").stdout.contains("ran-"));
    c.write("src/a.txt", "c\n");
    assert!(with_remote(&c, "reader").stderr.contains("remote cache upload failed"));
    c.write("src/a.txt", "cc\n");
    let r = Run::from(remote_cmd(&c, "reader").env("GIANT_CACHE_UPLOAD", "0").output().unwrap()).ok();
    assert!(r.stdout.contains("ran-") && !r.stderr.contains("upload failed"), "{}", r.all());
}

fn files_under(dir: &Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flat_map(|e| {
            let p = e.unwrap().path();
            if p.is_dir() { files_under(&p) } else { vec![p] }
        })
        .collect()
}

fn quiet(mut c: Command) -> Command {
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    c
}

/// Waits up to 10s for a file to hold `want`.
fn file_becomes(path: &Path, want: &str) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(10) {
        if fs::read_to_string(path).is_ok_and(|s| s == want) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

#[test]
fn watch_reruns_on_change() {
    use std::time::Duration;
    let p = Project::new(&[
        ("giant.toml", "[task.t]\nrun = 'cat in.txt >> log.txt'\ninputs = ['in.txt']\n"),
        ("in.txt", "one\n"),
    ]);
    let mut child = quiet(p.cmd(&["watch", "t"])).spawn().unwrap();
    let wait_for = |want: &str| file_becomes(&p.root().join("log.txt"), want);
    let first = wait_for("one\n");
    // Let the watcher take its snapshot before changing anything.
    std::thread::sleep(Duration::from_millis(500));
    p.write("in.txt", "two\n");
    let second = wait_for("one\ntwo\n");
    let _ = child.kill();
    let _ = child.wait();
    assert!(first && second, "log: {:?}", fs::read_to_string(p.root().join("log.txt")));
}

#[test]
fn watch_catches_edits_made_during_a_run() {
    let p = Project::new(&[
        ("giant.toml", "[task.t]\nrun = 'cat in.txt >> log.txt && sleep 1'\ninputs = ['in.txt']\n"),
        ("in.txt", "one\n"),
    ]);
    let mut child = quiet(p.cmd(&["watch", "t"])).spawn().unwrap();
    let first = file_becomes(&p.root().join("log.txt"), "one\n");
    p.write("in.txt", "two\n");
    let second = file_becomes(&p.root().join("log.txt"), "one\ntwo\n");
    let _ = child.kill();
    let _ = child.wait();
    assert!(first && second, "log: {:?}", fs::read_to_string(p.root().join("log.txt")));
}

#[test]
fn watch_waits_out_a_broken_root_config() {
    let p = Project::new(&[("giant.toml", "[workspace\n"), ("sub/giant.toml", "[task]\nt = 'echo ok > ../log.txt'\n")]);
    let mut child = quiet(p.cmd(&["watch", "t"])).current_dir(p.root().join("sub")).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    p.write("giant.toml", "[workspace]\n");
    let ran = file_becomes(&p.root().join("log.txt"), "ok\n");
    let _ = child.kill();
    let _ = child.wait();
    assert!(ran);
}

#[test]
fn env_values_expand() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[env]\nBIN = '$GIANT_ROOT/bin'\n"),
        ("app/giant.toml", "[env]\nPATHS = '${BIN}:${MISSING:-none}'\n[task]\nshow = 'echo $PATHS'\n"),
    ]);
    let out = p.run(&["//app:show"]).ok().stdout;
    assert_eq!(out.trim(), format!("{}/bin:none", p.root().display()));
}

#[test]
fn tasks_shadow_builtin_commands() {
    let p = Project::new(&[(
        "giant.toml",
        "[task]\nrun = 'echo task-run ${1:-}'\nlog = 'echo task-log'\nbuild = 'true'\n",
    )]);
    assert_eq!(p.run(&["run"]).ok().stdout, "task-run\n");
    assert_eq!(p.run(&["run", "x"]).ok().stdout, "task-run x\n");
    assert_eq!(p.run(&["-q", "log"]).ok().stdout, "task-log\n");
    assert!(p.run(&[]).ok().stdout.contains("--builtin"));
    // The built-in is still reachable.
    let r = p.run(&["--builtin", "log", "build"]);
    assert!(r.all().contains("no recorded run"), "{}", r.all());
}

#[test]
fn completion_candidates() {
    let p = Project::new(&[(
        "giant.toml",
        "[task.build]\nrun = 'x'\ndescription = 'Build it'\n[task._hidden]\nrun = 'y'\n",
    )]);
    let out = p.run(&["__complete"]).ok().stdout;
    assert!(out.contains("build\tBuild it\n"), "{out}");
    assert!(out.contains("\nwatch\t"), "{out}");
    assert!(!out.contains("_hidden") && !out.contains("__complete"), "{out}");
    assert!(p.run(&["completions", "zsh"]).ok().stdout.contains("compdef _giant giant"));
}

#[test]
fn extra_words_are_appended() {
    let p = Project::new(&[("giant.toml", "[task]\nt = 'echo got'\nuses = 'echo first=$1'\n")]);
    assert_eq!(p.run(&["t", "a b", "c"]).ok().stdout, "got a b c\n");
    assert_eq!(p.run(&["t", "--", "--flag"]).ok().stdout, "got --flag\n");
    assert_eq!(p.run(&["uses", "x", "y"]).ok().stdout, "first=x\n");
}

#[test]
fn rule_returning_several_tasks() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task.all]\nrule = '//rules/each.star:each'\n"),
        (
            "rules/each.star",
            r##"
def each(ctx):
    tasks = []
    for f in ctx.glob(["parts/*.txt"]):
        name = f.removeprefix("parts/").removesuffix(".txt")
        tasks.append(task(name = name, run = "tr a-z A-Z < {} > out/{}".format(f, name), inputs = [f], outputs = ["out/" + name]))
    tasks.append(task(run = "cat out/* > all.txt", deps = ["#" + t["name"] for t in tasks], inputs = ["out/*"], outputs = ["all.txt"]))
    return tasks
"##,
        ),
        ("parts/a.txt", "a\n"),
        ("parts/b.txt", "b\n"),
        ("out/.keep", ""),
    ]);
    let out = p.run(&["all"]).ok().stderr;
    assert!(out.contains("all#a") && out.contains("all#b"), "{out}");
    assert_eq!(p.read("all.txt"), "A\nB\n");

    // One changed part reruns only its own task and the combining one.
    p.write("parts/b.txt", "bb\n");
    let out = p.run(&["all"]).ok().stderr;
    assert!(out.contains("≡ all#a") && !out.contains("≡ all#b"), "{out}");
    assert_eq!(p.read("all.txt"), "A\nBB\n");

    // Generated tasks can be run on their own; unknown ones are an error.
    p.run(&["-f", "all#a"]).ok();
    let missing = p.run(&["all#zzz"]);
    assert!(missing.code != 0 && missing.stderr.contains("made no task //:all#zzz"), "{}", missing.stderr);
}

#[test]
fn argument_list_commands() {
    let p = Project::new(&[(
        "giant.toml",
        "[task.show]\nargs = ['*words']\nrun = [['printf', '[%s]', '{{words}}'], 'echo']\n[task.raw]\nrun = [['printf', '<%s>']]\n",
    )]);
    assert_eq!(p.run(&["show", "a b", "$HOME", "it's"]).ok().stdout, "[a b][$HOME][it's]\n");
    assert_eq!(p.run(&["raw", "x y", "z"]).ok().stdout, "<x y><z>");
}

#[test]
fn cpus_limit_parallelism() {
    let task = |cpus: &str| format!("run = 'echo start >> log; sleep 0.3; echo end >> log'\ncpus = {cpus}\n");
    let toml = format!("[task]\nall = {{ deps = ['a', 'b'] }}\n[task.a]\n{}[task.b]\n{}", task("2"), task("2"));
    let p = Project::new(&[("giant.toml", &toml)]);
    p.run(&["-j", "2", "all"]).ok();
    assert_eq!(p.read("log"), "start\nend\nstart\nend\n");

    // With one slot each, both run at once: each waits until the other has
    // started ($0 is the task name), and gives up after ten seconds.
    let meet = "run = 'touch $0.up; i=0; until [ -f a.up ] && [ -f b.up ]; do i=$((i+1)); [ $i -lt 1000 ] || exit 1; sleep 0.01; done'\ncpus = 1\n";
    let toml = format!("[task]\nall = {{ deps = ['a', 'b'] }}\n[task.a]\n{meet}[task.b]\n{meet}");
    let p = Project::new(&[("giant.toml", &toml)]);
    p.run(&["-j", "2", "all"]).ok();
}

#[test]
fn tasks_get_a_jobserver() {
    let p = Project::new(&[("giant.toml", "[task]\nt = 'echo \"$MAKEFLAGS\"'\n")]);
    assert!(p.run(&["t"]).ok().stdout.contains("--jobserver-auth="));
    // GIANT_JOBS is the run's -j, for tools that take one of their own.
    let p = Project::new(&[("giant.toml", "[task]\nt = 'echo $GIANT_JOBS'\n")]);
    assert_eq!(p.run(&["-j", "3", "t"]).ok().stdout.trim(), "3");
    let p = Project::new(&[("giant.toml", "[task.bad]\nrun = 'true'\ncpus = 0\n")]);
    assert!(p.run(&["bad"]).stderr.contains("positive number"));
}

#[test]
fn gc_a_directory_outside_a_workspace() {
    let a = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n")]);
    a.run(&["count"]).ok();
    let elsewhere = Project::new(&[]);
    let dir = a.cache.to_str().unwrap();
    let out = elsewhere.run(&["cache", "gc", "--dir", dir, "--max-size", "0"]).ok();
    assert!(out.stdout.starts_with("removed 2 actions"), "{}", out.all());
}

#[test]
fn dash_c_with_cache_gc_trims_the_workspace_cache() {
    let p = Project::new(&[("giant.toml", CACHED), ("src/a.txt", "a\n"), ("cas/ab/abcdef", "mine\n")]);
    p.run(&["count"]).ok();
    let out = p.run(&["-C", p.root().to_str().unwrap(), "cache", "gc", "--max-size", "0"]).ok();
    assert!(out.stdout.starts_with("removed"), "{}", out.all());
    assert!(p.root().join("cas/ab/abcdef").exists());
}

#[test]
fn init_reports_broken_rule_tasks() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task.old]\nrule = '//r.star:gone'\n"),
        ("r.star", "def gone(ctx):\n    fail('no crate named old')\n"),
    ]);
    let out = p.run(&["init"]).ok();
    assert!(out.stderr.contains("//:old is broken") && out.stderr.contains("no crate named old"), "{}", out.all());
    assert_eq!(p.run(&["init", "--check"]).code, 1);
}

#[test]
fn restore_removes_stale_output_files() {
    let p = Project::new(&[(
        "giant.toml",
        "[task.gen]\nrun = 'mkdir -p out && cp in/* out/'\ninputs = ['in/']\noutputs = ['out/']\n",
    )]);
    p.write("in/a.txt", "a");
    p.run(&["gen"]).ok();
    p.write("in/b.txt", "b");
    p.run(&["gen"]).ok();
    // Back to the first state: a cache hit, and out/b.txt from the second run must go.
    fs::remove_file(p.root().join("in/b.txt")).unwrap();
    p.run(&["gen"]).ok();
    assert!(p.root().join("out/a.txt").exists());
    assert!(!p.root().join("out/b.txt").exists());
}

#[test]
fn workspace_inputs_count_for_every_cached_task() {
    let p = Project::new(&[
        (
            "giant.toml",
            r#"
            [workspace]
            inputs = ["tool.lock", "$TOOL_FLAGS"]

            [task.build]
            run = "cat a.h > out.txt && echo 'out.txt: a.h' > out.d && echo ran"
            inputs = ["a.h"]
            outputs = ["out.txt"]
            depfile = "out.d"
            "#,
        ),
        ("a.h", "a\n"),
        ("tool.lock", "v1\n"),
    ]);
    assert!(p.run(&["build"]).ok().stdout.contains("ran"));
    assert!(!p.run(&["build"]).ok().stdout.contains("ran"));
    // The dep file doesn't list tool.lock, but it still counts.
    p.write("tool.lock", "v2\n");
    assert!(p.run(&["build"]).ok().stdout.contains("ran"));
    assert!(p.run(&["why", "build"]).ok().stdout.contains("cache hit"));
    let r = Run::from(p.cmd(&["build"]).env("TOOL_FLAGS", "-O3").output().unwrap()).ok();
    assert!(r.stdout.contains("ran"), "{}", r.all());
}

#[test]
fn init_discovers_flake_packages() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("flake.nix", "{}\n"),
        (
            "fake/nix",
            "#!/bin/sh\ncase \"$1\" in\n  eval) printf x86_64-linux ;;\n  flake) echo '{\"packages\": {\"x86_64-linux\": {\"default\": {}, \"image\": {}}, \"aarch64-linux\": {\"other\": {}}}}' ;;\nesac\n",
        ),
    ]);
    fs::set_permissions(p.root().join("fake/nix"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", p.root().join("fake").display(), std::env::var("PATH").unwrap());
    let out = Run::from(p.cmd(&["init", "nix"]).env("PATH", path).output().unwrap()).ok();
    assert!(out.stdout.contains("added //:nix-default") && out.stdout.contains("added //:nix-image"), "{}", out.all());
    assert!(!out.stdout.contains("nix-other"), "{}", out.all());
    assert!(p.read("giant.toml").contains(r#"run = [["nix", "build", ".#image"]]"#));
}

#[test]
fn arguments_in_outputs() {
    let p = Project::new(&[
        (
            "giant.toml",
            "[task.build]\nargs = ['profile=dev']\nrun = 'mkdir -p out/{{profile}} && cp src.txt out/{{profile}}/app && echo ran'\ninputs = ['src.txt']\noutputs = ['out/{{profile}}/app']\n",
        ),
        ("src.txt", "x\n"),
    ]);
    assert!(p.run(&["build"]).ok().stdout.contains("ran"));
    assert!(p.run(&["build", "release"]).ok().stdout.contains("ran"));
    // Each profile is its own cache entry, restored to its own path.
    fs::remove_dir_all(p.root().join("out")).unwrap();
    assert!(!p.run(&["build", "release"]).ok().stdout.contains("ran"));
    assert!(p.root().join("out/release/app").exists() && !p.root().join("out/dev").exists());
}

#[test]
fn init_skips_flakes_without_nix() {
    let p = Project::new(&[("giant.toml", "[workspace]\n"), ("flake.nix", "{}\n")]);
    let out = Run::from(p.cmd(&["init", "nix"]).env("PATH", p.root().join("empty")).output().unwrap()).ok();
    assert!(!out.all().contains("warning"), "{}", out.all());
}

#[test]
fn multi_value_arguments_in_inputs() {
    let p = Project::new(&[
        ("giant.toml", "[task.cat]\nargs = ['+files']\nrun = 'cat {{files}} && echo ran'\ninputs = ['{{files}}']\n"),
        ("a.txt", "a\n"),
        ("b.txt", "b\n"),
    ]);
    assert!(p.run(&["cat", "a.txt", "b.txt"]).ok().stdout.contains("ran"));
    p.write("b.txt", "b2\n");
    assert!(p.run(&["cat", "a.txt", "b.txt"]).ok().stdout.contains("ran"));
    assert!(!p.run(&["cat", "a.txt", "b.txt"]).ok().stdout.contains("ran"));
}

#[test]
fn recursive_dep_skips_the_task_itself() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task.test]\ndeps = ['//...:test']\n"),
        ("a/giant.toml", "[task]\ntest = 'echo a-ran'\n"),
        ("b/giant.toml", "[task]\ntest = 'echo b-ran'\n"),
    ]);
    let out = p.run(&["test"]).ok();
    assert!(out.stdout.contains("a-ran") && out.stdout.contains("b-ran"), "{}", out.all());
}

#[test]
fn package_label_lists_its_tasks() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task]\nfmt = 'true'\n"),
        ("svc/api/giant.toml", "[task.deploy]\ndescription = 'Ship it'\nrun = 'echo deployed'\n"),
    ]);
    let out = p.run(&["//svc/api"]).ok();
    assert!(out.stdout.contains("deploy") && out.stdout.contains("Ship it"), "{}", out.all());
    assert!(!out.stdout.contains("deployed"), "{}", out.all());
    assert_ne!(p.run(&["//nope"]).code, 0);
}

#[test]
fn task_help_explains_a_task() {
    let p = Project::new(&[(
        "giant.toml",
        "[workspace]\n[task.deploy]\ndescription = '''Deploy to an environment\n\nRolls out the api and waits for it.'''\nargs = ['env', 'region=eu']\ndeps = ['build']\nrun = 'echo deploying {{env}}'\n[task]\nbuild = 'true'\necho = 'echo'\n",
    )]);
    let out = p.run(&["deploy", "--help"]).ok();
    for want in [
        "giant deploy <env> [region=eu]",
        "Rolls out the api",
        "echo deploying {{env}}",
        "deps",
        "no, it has no inputs",
    ] {
        assert!(out.stdout.contains(want), "missing {want:?} in\n{}", out.all());
    }
    // Only the first line of a description goes in the list.
    let list = p.run(&[]).ok();
    assert!(list.stdout.contains("Deploy to an environment") && !list.stdout.contains("Rolls out"), "{}", list.all());
    // After `--`, --help goes to the command.
    assert!(p.run(&["echo", "--", "--help"]).ok().stdout.contains("--help"));
}

#[test]
fn only_failing_output_is_printed_off_a_terminal() {
    let p = Project::new(&[(
        "giant.toml",
        "[workspace]\n[task]\nquiet = 'echo noise-from-quiet'\nbad = 'echo clue-from-bad; exit 3'\n[task.both]\ndeps = ['quiet', 'bad']\n",
    )]);
    let mut c = Command::new(env!("CARGO_BIN_EXE_giant"));
    c.arg("both")
        .current_dir(p.root())
        .env("GIANT_CACHE_DIR", p.root().join(".c"))
        .env("NO_COLOR", "1")
        .env_remove("CI");
    let out = Run::from(c.output().unwrap());
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(out.all().contains("clue-from-bad"), "{}", out.all());
    assert!(!out.all().contains("noise-from-quiet"), "{}", out.all());
}

#[test]
fn cache_false_always_runs() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task.live]\ninputs = ['in.txt']\ncache = false\nrun = 'echo ran-live'\n"),
        ("in.txt", "x"),
    ]);
    for _ in 0..2 {
        assert!(p.run(&["live"]).ok().stdout.contains("ran-live"));
    }
    assert!(p.run(&["live", "--help"]).ok().stdout.contains("cache = false"));
    assert!(!p.run(&["list"]).ok().stdout.contains("◆"));
}

#[test]
fn argument_choices_are_checked() {
    let p = Project::new(&[(
        "giant.toml",
        "[workspace]\n[task.deploy]\nargs = ['env']\nchoices = { env = ['staging', 'prod'] }\nrun = 'echo to-{{env}}'\n",
    )]);
    assert!(p.run(&["deploy", "staging"]).ok().stdout.contains("to-staging"));
    let bad = p.run(&["deploy", "prdo"]);
    assert_ne!(bad.code, 0);
    assert!(bad.stderr.contains("pick one of staging, prod"), "{}", bad.all());
    assert!(p.run(&["deploy", "--help"]).ok().stdout.contains("env: staging, prod"));
}

#[test]
fn confirm_needs_yes_without_a_terminal() {
    let p = Project::new(&[(
        "giant.toml",
        "[workspace]\n[task.deploy]\nargs = ['env']\nconfirm = 'Deploy to {{ env }}?'\nrun = 'echo deployed-{{env}}'\n",
    )]);
    let out = p.run(&["deploy", "prod"]);
    assert_ne!(out.code, 0);
    assert!(out.stderr.contains("Deploy to prod?") && out.stderr.contains("--yes"), "{}", out.all());
    assert!(!out.all().contains("deployed-"), "{}", out.all());
    assert!(p.run(&["--yes", "deploy", "prod"]).ok().stdout.contains("deployed-prod"));
    // A dry run asks nothing.
    assert_eq!(p.run(&["-n", "deploy", "prod"]).code, 0);
}

#[test]
fn gocacheprog_stores_and_returns_bodies() {
    use std::io::{BufRead, BufReader, Write};
    let p = Project::new(&[("giant.toml", "[workspace]\n")]);
    let mut child = p
        .cmd(&["cache", "gocacheprog"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = || serde_json::from_str::<serde_json::Value>(&lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(next()["KnownCommands"], serde_json::json!(["get", "put", "close"]));
    // "aGVsbG8=" is "hello"; IDs are base64 bytes too.
    writeln!(stdin, r#"{{"ID":1,"Command":"get","ActionID":"AQI="}}"#).unwrap();
    assert_eq!(next()["Miss"], true);
    writeln!(stdin, r#"{{"ID":2,"Command":"put","ActionID":"AQI=","OutputID":"AwQ=","BodySize":5}}"#).unwrap();
    writeln!(stdin, "\n\"aGVsbG8=\"").unwrap();
    assert_eq!(next()["ID"], 2);
    writeln!(stdin, r#"{{"ID":3,"Command":"get","ActionID":"AQI="}}"#).unwrap();
    let hit = next();
    assert_eq!((hit["OutputID"].as_str(), hit["Size"].as_u64()), (Some("AwQ="), Some(5)));
    assert_eq!(std::fs::read_to_string(hit["DiskPath"].as_str().unwrap()).unwrap(), "hello");
    writeln!(stdin, r#"{{"ID":4,"Command":"close"}}"#).unwrap();
    assert_eq!(next()["ID"], 4);
    assert!(child.wait().unwrap().success());
}

/// A project with a remote that's never contacted (the task isn't cached).
fn compilers_project(on: bool, task: &str) -> Project {
    Project::new(&[(
        "giant.toml",
        &format!(
            "[workspace]\n[workspace.cache]\nremote = 'http://127.0.0.1:1'\ncompilers = {on}\n[task]\nshow = '{task}'\n"
        ),
    )])
}

fn with_path(p: &Project, args: &[&str], dir: &Path) -> Command {
    let mut c = p.cmd(args);
    c.env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()))
        .env_remove("GOCACHEPROG")
        .env_remove("RUSTC_WRAPPER");
    c
}

#[test]
fn compilers_setting_wires_go() {
    let show = "echo \"[${GOCACHEPROG-}]\"";
    let p = compilers_project(true, show);
    let out = Run::from(p.cmd(&["show"]).env_remove("GOCACHEPROG").output().unwrap()).ok();
    assert!(out.stdout.contains("cache gocacheprog]"), "{}", out.all());
    let off = Run::from(p.cmd(&["show"]).env_remove("GOCACHEPROG").env("GIANT_CACHE_COMPILERS", "0").output().unwrap());
    assert!(off.ok().stdout.contains("[]"));
    let mine = Run::from(p.cmd(&["show"]).env("GOCACHEPROG", "mine").output().unwrap());
    assert!(mine.ok().stdout.contains("[mine]"));
    let p = compilers_project(false, show);
    assert!(Run::from(p.cmd(&["show"]).env_remove("GOCACHEPROG").output().unwrap()).ok().stdout.contains("[]"));
}

#[test]
fn gocacheprog_command_reaches_the_builtin() {
    let p = Project::new(&[(
        "giant.toml",
        "[workspace]\n[workspace.cache]\nremote = 'http://127.0.0.1:1'\ncompilers = true\n[task]\ncache = 'echo hijacked'\ngo = 'eval \"$GOCACHEPROG\" < /dev/null'\n[task.own]\nrun = 'echo \"[$GOCACHEPROG]\"'\nenv = { GOCACHEPROG = 'off' }\n",
    )]);
    let out = Run::from(p.cmd(&["go"]).env_remove("GOCACHEPROG").output().unwrap()).ok();
    assert!(out.stdout.contains("KnownCommands") && !out.stdout.contains("hijacked"), "{}", out.all());
    let own = Run::from(p.cmd(&["own"]).env_remove("GOCACHEPROG").output().unwrap()).ok();
    assert!(own.stdout.contains("[off]"), "{}", own.all());
}

#[test]
fn broken_sccache_is_skipped_with_a_warning() {
    let p = compilers_project(true, "echo \"[${RUSTC_WRAPPER-}]\"");
    let bin = p.root().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("sccache"), "#!/bin/sh\nexit 1\n").unwrap();
    let mut perms = std::fs::metadata(bin.join("sccache")).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(bin.join("sccache"), perms).unwrap();
    let out = Run::from(with_path(&p, &["show"], &bin).output().unwrap()).ok();
    assert!(out.stdout.contains("[]") && out.stderr.contains("compiling without it"), "{}", out.all());
}

#[test]
fn sccache_server_lives_as_long_as_the_run() {
    let Some(dir) = std::env::split_paths(&std::env::var_os("PATH").unwrap()).find(|d| d.join("sccache").is_file())
    else {
        eprintln!("skipped: no sccache on PATH");
        return;
    };
    let p = compilers_project(
        true,
        "echo \"[$RUSTC_WRAPPER][$SCCACHE_SERVER_PORT]\"; sccache --show-stats >/dev/null && echo server-up",
    );
    // sccache won't start against a remote it can't reach.
    let remote = tempfile::tempdir().unwrap();
    let server = serve(remote.path(), None);
    // Without SCCACHE_DIR, sccache's disk level goes in giant's cache directory.
    let mut cmd = with_path(&p, &["show"], &dir);
    cmd.env_remove("SCCACHE_DIR").env("GIANT_REMOTE_CACHE", &server.1);
    let out = Run::from(cmd.output().unwrap()).ok();
    assert!(out.stdout.contains("[sccache][") && out.stdout.contains("server-up"), "{}", out.all());
    let port = out.stdout.split("][").nth(1).and_then(|s| s.split(']').next()).unwrap().to_string();
    assert!(std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_err(), "server outlived the run");
}

#[test]
fn cargo_rules_follow_workspace_config() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("Cargo.toml", "[workspace]\nmembers = ['crates/x']\nresolver = '3'\n"),
        ("crates/x/Cargo.toml", "[package]\nname = 'x'\nedition = '2024'\n"),
        ("crates/x/src/main.rs", "fn main() { println!(\"x\"); }\n#[test]\nfn t() {}\n"),
        // Not a member: cargo refuses to read it, and discovery skips it.
        ("tests/fixtures/f/Cargo.toml", "[package]\nname = 'f'\nedition = '2024'\n"),
        ("tests/fixtures/f/src/lib.rs", ""),
        // A cargo-fuzz crate needs nightly and `cargo fuzz`, so it gets no tasks.
        (
            "fuzz/Cargo.toml",
            "[package]\nname = 'fuzz'\nedition = '2024'\n[package.metadata]\ncargo-fuzz = true\n[workspace]\nmembers = ['.']\n",
        ),
        ("fuzz/src/lib.rs", ""),
    ]);
    let init = p.run(&["init"]).ok();
    assert!(!init.stderr.contains("failed"), "{}", init.all());
    assert!(p.read("crates/x/giant.toml").contains("cargo_test"), "{}", init.all());
    assert!(!p.root().join("fuzz/giant.toml").exists(), "{}", init.all());

    p.run(&["//crates/x:test"]).ok();
    assert!(p.run(&["//crates/x:test"]).ok().stderr.contains("up to date"));
    p.write("Cargo.toml", "[workspace]\nmembers = ['crates/x']\nresolver = '3'\n[profile.dev]\nopt-level = 1\n");
    let out = p.run(&["//crates/x:test"]).ok();
    assert!(!out.stderr.contains("up to date"), "{}", out.all());

    let outside = tempfile::tempdir().unwrap();
    let out = Run::from(p.cmd(&["//crates/x:x"]).env("CARGO_TARGET_DIR", outside.path()).output().unwrap());
    assert!(out.stderr.contains("outside the workspace, so giant can't cache"), "{}", out.all());
}

#[test]
fn go_binary_follows_locally_replaced_modules() {
    if !std::env::split_paths(&std::env::var_os("PATH").unwrap()).any(|d| d.join("go").is_file()) {
        eprintln!("skipped: no go on PATH");
        return;
    }
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("app/giant.toml", "[task.app]\nrule = 'go_binary'\n"),
        (
            "app/go.mod",
            "module example.com/app\ngo 1.22\nrequire example.com/lib v0.0.0\nreplace example.com/lib => ../lib\n",
        ),
        ("app/main.go", "package main\nimport (\"fmt\"; \"example.com/lib\")\nfunc main() { fmt.Println(lib.V()) }\n"),
        ("lib/go.mod", "module example.com/lib\ngo 1.22\n"),
        ("lib/lib.go", "package lib\nfunc V() string { return \"one\" }\n"),
    ]);
    let build = || Run::from(p.cmd(&["//app:app"]).env("CGO_ENABLED", "0").output().unwrap()).ok();
    build();
    p.write("lib/lib.go", "package lib\nfunc V() string { return \"two\" }\n");
    let out = build();
    assert!(!out.stderr.contains("up to date"), "{}", out.all());
}

#[test]
fn symlinks_are_inputs_and_outputs_as_links() {
    let p = Project::new(&[
        (
            "giant.toml",
            "[task.gen]\nrun = 'mkdir -p out/d && echo hi > out/f && ln -sfn f out/link && ln -sfn d out/dirlink && echo ran'\ninputs = ['src/**']\noutputs = ['out/**']\n",
        ),
        ("src/a.txt", "a\n"),
    ]);
    std::os::unix::fs::symlink("../elsewhere", p.root().join("src/dangling")).unwrap();
    std::os::unix::fs::symlink("/", p.root().join("src/dir")).unwrap();
    assert!(p.run(&["gen"]).ok().stdout.contains("ran"));
    std::fs::remove_dir_all(p.root().join("out")).unwrap();
    let out = p.run(&["gen"]).ok();
    assert!(!out.stdout.contains("ran"), "{}", out.all());
    assert_eq!(std::fs::read_link(p.root().join("out/link")).unwrap(), Path::new("f"));
    assert_eq!(std::fs::read_link(p.root().join("out/dirlink")).unwrap(), Path::new("d"));
    // A link pointing somewhere else is a change.
    std::fs::remove_file(p.root().join("src/dangling")).unwrap();
    std::os::unix::fs::symlink("../other", p.root().join("src/dangling")).unwrap();
    assert!(p.run(&["gen"]).ok().stdout.contains("ran"));
}

#[test]
fn nested_workspace_is_left_to_itself() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task]\nbuild = 'echo outer'\n"),
        ("lib/giant.toml", "[task]\nbuild = 'echo lib'\n"),
        ("examples/demo/giant.toml", "[workspace]\n[task]\nbuild = 'echo demo'\n"),
    ]);
    let out = p.run(&["//...:build"]).ok();
    assert!(
        out.stdout.contains("outer") && out.stdout.contains("lib") && !out.stdout.contains("demo"),
        "{}",
        out.all()
    );
    let inner = Run::from(p.cmd(&["build"]).current_dir(p.root().join("examples/demo")).output().unwrap()).ok();
    assert!(inner.stdout.contains("demo"), "{}", inner.all());
}

#[test]
fn events_on_stdout_stay_parseable() {
    let p =
        Project::new(&[("giant.toml", "[task]\na = 'echo from-a'\nb = 'echo from-b'\nboth = { deps = ['a', 'b'] }\n")]);
    for task in ["a", "both"] {
        let out = p.run(&["--events", "-", task]).ok();
        for line in out.stdout.lines() {
            assert!(serde_json::from_str::<serde_json::Value>(line).is_ok(), "not JSON: {line}\n{}", out.all());
        }
        assert!(out.stderr.contains("from-a"), "{}", out.all());
    }
}

#[test]
fn exists_skips_a_result_found_elsewhere() {
    let p = Project::new(&[
        (
            "giant.toml",
            "[task.image]\nrun = 'mkdir -p reg && touch reg/$GIANT_KEY && echo built'\nexists = 'test -e reg/$GIANT_KEY'\ninputs = ['src/**']\n",
        ),
        ("src/a", "1"),
    ]);
    let fresh_runner = || fs::remove_dir_all(&p.cache).and(fs::remove_dir_all(p.root().join(".giant"))).unwrap();
    assert!(p.run(&["image"]).ok().stdout.contains("built"));
    // Same inputs on a machine with an empty cache: the check finds it.
    fresh_runner();
    let out = p.run(&["image"]).ok();
    assert!(!out.stdout.contains("built") && out.all().contains("exists"), "{}", out.all());
    // New inputs, new key: the check fails and the task runs.
    p.write("src/a", "2");
    assert!(p.run(&["image"]).ok().stdout.contains("built"));
    // --force builds without asking.
    assert!(p.run(&["--force", "image"]).ok().stdout.contains("built"));
    assert_eq!(fs::read_dir(p.root().join("reg")).unwrap().count(), 2);
}

#[test]
fn log_keeps_the_last_run_even_when_it_failed() {
    let p = Project::new(&[
        (
            "giant.toml",
            "[task.build]\nrun = 'cat mode; test \"$(cat mode)\" = good'\ninputs = ['mode']\n[task.lint]\nrun = 'echo lint failed; exit 1'\n[task.fmt]\nrun = 'true'\n",
        ),
        ("mode", "bad\n"),
    ]);
    // A cached task that fails keeps its output.
    assert_eq!(p.run(&["build"]).code, 1);
    assert!(p.run(&["log", "build"]).ok().stdout.contains("bad"));
    // So does an uncached one, when it ran alongside others.
    assert_ne!(p.run(&["fmt", "lint"]).code, 0);
    assert!(p.run(&["log", "lint"]).ok().stdout.contains("lint failed"));
    // A pass replaces it, and a cache hit shows the cached run's output.
    p.write("mode", "good\n");
    p.run(&["build"]).ok();
    p.run(&["build"]).ok();
    assert!(p.run(&["log", "build"]).ok().stdout.contains("good"));
}

#[test]
fn init_says_which_tool_is_missing() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("tool/go.mod", "module x\n"),
        ("Dockerfile", "FROM scratch\nCOPY target/release/a /a\n"),
    ]);
    let empty = p.root().join("empty-path");
    fs::create_dir(&empty).unwrap();
    let out = Run::from(p.cmd(&["init"]).env("PATH", &empty).output().unwrap());
    assert!(out.stderr.contains("cargo isn't on PATH, so crates weren't discovered"), "{}", out.all());
    assert!(out.stderr.contains("go isn't on PATH"), "{}", out.all());
    assert!(!out.stderr.contains("Traceback"), "{}", out.all());
    assert!(out.stdout.contains("added //:image"), "{}", out.all());
}

#[test]
fn misses_that_share_a_batch_run_as_one_command() {
    // `t.sh` records its arguments and fails for any name listed in `bad`.
    let pkg = |name: &str| {
        format!(
            "[task.test]\ndir = '//'\nrun = [['sh', 't.sh', 'solo', '{name}']]\ninputs = ['src/**']\n\
             batch = {{ group = 't', run = ['sh', 't.sh'], each = ['{name}'], after = ['end'] }}\n"
        )
    };
    let script = "echo \"$*\" >> calls\nfor x in \"$@\"; do grep -qx \"$x\" bad && { echo \"$x failed\"; exit 1; }; done\necho ok\n";
    let p = Project::new(&[
        ("giant.toml", ""),
        ("t.sh", script),
        ("bad", ""),
        ("a/giant.toml", &pkg("a")),
        ("b/giant.toml", &pkg("b")),
        ("c/giant.toml", &pkg("c")),
        ("a/src/x", "1"),
        ("b/src/x", "1"),
        ("c/src/x", "1"),
    ]);
    let calls = || {
        let c = p.read("calls");
        fs::remove_file(p.root().join("calls")).unwrap();
        c
    };
    let out = p.run(&["//...:test"]).ok();
    assert_eq!(calls(), "a b c end\n");
    assert_eq!(out.stdout.matches("ok").count(), 1, "one command for all three");
    // The batch's time shows once, on its lead.
    assert!(out.stderr.contains("a batch of 3"), "{}", out.stderr);
    assert_eq!(out.stderr.matches("batched with a:test").count(), 2, "{}", out.stderr);
    assert_eq!(p.run(&["log", "//c:test"]).ok().stdout, "$ sh t.sh a b c end\nok\n", "the batch's log");
    // Each task is cached under its own key.
    let out = p.run(&["//...:test"]).ok();
    assert!(!p.root().join("calls").exists(), "{}", out.all());
    // Two misses batch, the hit stays a hit.
    p.write("a/src/x", "2");
    p.write("c/src/x", "2");
    p.run(&["//...:test"]).ok();
    assert_eq!(calls(), "a c end\n");
    // A batch of one runs the task's own command.
    p.write("b/src/x", "2");
    p.run(&["//...:test"]).ok();
    assert_eq!(calls(), "solo b\n");
    // A failed batch reruns its tasks alone to find which ones failed. The
    // others pass and are cached.
    p.write("bad", "b\n");
    for t in ["a", "b", "c"] {
        p.write(&format!("{t}/src/x"), "3");
    }
    let out = p.run(&["//...:test"]);
    assert_eq!(out.code, 1, "{}", out.all());
    // The reruns run in parallel, in any order.
    let reruns = calls();
    let mut lines: Vec<_> = reruns.lines().collect();
    lines[1..].sort();
    assert_eq!(lines, ["a b c end", "solo a", "solo b", "solo c"]);
    // Run alone, each shows its own time.
    assert!(!out.stderr.contains("batched with") && !out.stderr.contains("a batch of"), "{}", out.stderr);
    p.write("bad", "");
    p.run(&["//...:test"]).ok();
    assert_eq!(calls(), "solo b\n");
}

#[test]
fn cargo_tests_and_lints_of_changed_crates_batch() {
    let manifest = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let tasks = |name: &str| {
        format!(
            "[task.test]\nrule = 'cargo_test'\ncrate = '{name}'\n[task.clippy]\nrule = 'cargo_clippy'\ncrate = '{name}'\n"
        )
    };
    let lib = "#[test]\nfn works() {}\n";
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
        ("giant.toml", ""),
        ("a/Cargo.toml", &manifest("a")),
        ("a/src/lib.rs", lib),
        ("a/giant.toml", &tasks("a")),
        ("b/Cargo.toml", &manifest("b")),
        ("b/src/lib.rs", lib),
        ("b/giant.toml", &tasks("b")),
    ]);
    let commands = |args: &[&str]| -> Vec<String> {
        let out = p.run(&[&["--events", "-"], args].concat()).ok();
        out.stdout
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|e| e["event"] == "command")
            .map(|e| e["command"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(commands(&["//...:test"]), ["cargo test -p a -p b --no-fail-fast"]);
    assert_eq!(commands(&["//...:clippy"]), ["cargo clippy -p a -p b --all-targets --keep-going -- -D warnings"]);
    assert!(commands(&["//...:test"]).is_empty(), "both cached");
    p.write("b/src/lib.rs", "#[test]\nfn still_works() {}\n");
    assert_eq!(commands(&["//...:test"]), ["cargo test -p b --no-fail-fast"]);
    // A lint in a fails it alone: b passes in the batch without running again.
    p.write("a/src/lib.rs", "pub fn f() {\n    let unused = 1;\n}\n");
    p.write("b/src/lib.rs", "pub fn g() {}\n");
    // Colored output, as in CI, still names the crate.
    let out = Run::from(p.cmd(&["--events", "-", "//...:clippy"]).env("CARGO_TERM_COLOR", "always").output().unwrap());
    assert_ne!(out.code, 0);
    assert_eq!(out.stdout.matches("\"event\":\"command\"").count(), 1, "{}", out.stderr);
    assert!(commands(&["//b:clippy"]).is_empty(), "b passed");
    // The same for a failing test, and for a build error, after which b's tests never ran.
    let failing = |a: &str, b: &str| {
        p.write("a/src/lib.rs", a);
        p.write("b/src/lib.rs", b);
        let out = p.run(&["--events", "-", "//...:test"]);
        assert_ne!(out.code, 0);
        (out.stdout.matches("\"event\":\"command\"").count(), out.stderr)
    };
    let (n, stderr) = failing("#[test]\nfn fails() {\n    panic!()\n}\n", "#[test]\nfn passes() {}\n");
    assert_eq!(n, 1, "{stderr}");
    assert!(commands(&["//b:test"]).is_empty(), "b passed");
    let (n, stderr) = failing("#[test]\nfn broken() {\n    let _: u8 = \"\";\n}\n", "#[test]\nfn passes_again() {}\n");
    assert_eq!(n, 2, "b runs again: {stderr}");
    assert!(stderr.contains("✗ a:test") && !stderr.contains("✗ b:test"), "{stderr}");
}

#[test]
fn cargo_crates_declare_data_they_read_outside_their_directory() {
    let tasks = |name: &str| format!("[task.test]\nrule = 'cargo_test'\ncrate = '{name}'\n");
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
        ("giant.toml", ""),
        // a embeds a file from outside its directory, so it declares it, and b, built on a, gets it too.
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [package.metadata.giant]\ndata = [\"../shared/greeting.txt\"]\n",
        ),
        ("a/src/lib.rs", "pub const GREETING: &str = include_str!(\"../../shared/greeting.txt\");\n"),
        ("a/giant.toml", &tasks("a")),
        (
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\na = { path = \"../a\" }\n",
        ),
        ("b/src/lib.rs", "#[test]\nfn greets() {\n    assert!(a::GREETING.starts_with(\"hi\"));\n}\n"),
        ("b/giant.toml", &tasks("b")),
        ("shared/greeting.txt", "hi\n"),
        ("shared/other.txt", ""),
    ]);
    p.run(&["//...:test"]).ok();
    p.write("shared/other.txt", "unrelated");
    assert!(p.run(&["//...:test"]).ok().all().contains("up to date"));
    p.write("shared/greeting.txt", "bye\n");
    let out = p.run(&["//...:test"]);
    assert_ne!(out.code, 0, "b sees the new greeting: {}", out.all());
    assert!(out.all().contains("✗ b:test"), "{}", out.all());
}

#[test]
fn cargo_tests_can_run_with_nextest() {
    // The fake prints a failure the way nextest does for each crate listed in `bad`, and a build
    // error the way cargo does for one listed in `broken`.
    let fake = "#!/bin/sh\necho \"$@\" >> \"$GIANT_ROOT/calls\"\ncode=0\n\
                for c in $(cat \"$GIANT_ROOT/broken\"); do case \" $* \" in *\" $c \"*) echo \"error: could not compile \\`$c\\` (lib test) due to 1 previous error\"; exit 101;; esac; done\n\
                for c in $(cat \"$GIANT_ROOT/bad\"); do echo \"        FAIL [   0.004s] (1/2) $c::it works\"; code=100; done\n\
                echo '  TRY 1 FAIL [   0.001s] a flaky'\nexit $code\n";
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
        ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("b/Cargo.toml", "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("a/src/lib.rs", ""),
        ("b/src/lib.rs", ""),
        ("bad", ""),
        ("broken", ""),
        ("bin/cargo-nextest", fake),
    ]);
    let bin = p.root().join("bin");
    fs::set_permissions(bin.join("cargo-nextest"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |args: &[&str]| Run::from(p.cmd(args).env("PATH", &path).output().unwrap());
    let calls = || {
        let c = p.read("calls");
        fs::remove_file(p.root().join("calls")).unwrap();
        c
    };
    // With cargo-nextest installed, init picks it.
    run(&["init"]).ok();
    assert!(p.read("a/giant.toml").contains("runner = \"nextest\""), "{}", p.read("a/giant.toml"));
    run(&["//...:test"]).ok();
    assert_eq!(calls(), "nextest run -p a -p b --no-tests=pass --no-fail-fast\n");
    // When b fails, the output says so: a passes without running again.
    p.write("a/src/lib.rs", "// 2\n");
    p.write("b/src/lib.rs", "// 2\n");
    p.write("bad", "b\n");
    let out = run(&["//...:test"]);
    assert_eq!(out.code, 100, "{}", out.all());
    assert_eq!(calls(), "nextest run -p a -p b --no-tests=pass --no-fail-fast\n");
    p.write("bad", "");
    run(&["//...:test"]).ok();
    assert_eq!(calls(), "nextest run -p b --no-tests=pass --no-fail-fast\n");
    // A crate in `broken` fails to build, and no tests run: b fails and a runs again.
    p.write("broken", "b\n");
    p.write("a/src/lib.rs", "// 3\n");
    p.write("b/src/lib.rs", "// 3\n");
    assert_eq!(run(&["//...:test"]).code, 101);
    assert_eq!(
        calls(),
        "nextest run -p a -p b --no-tests=pass --no-fail-fast\nnextest run -p a --no-tests=pass --no-fail-fast\n"
    );
}

#[test]
fn words_for_a_task_without_a_command_are_an_error() {
    let p = Project::new(&[("giant.toml", "[task]\nlint = 'true'\n[task.ci]\ndeps = ['lint']\n")]);
    let out = p.run(&["ci", "--events", "f"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("`//:ci` has no command to pass `--events f` to; giant's own flags go before the task name"),
        "{}",
        out.stderr
    );
    assert!(p.run(&["ci", "x"]).stderr.contains("`//:ci` has no command to pass `x` to\n"));
    p.run(&["--events", "f", "ci"]).ok();
    assert!(p.read("f").contains("task_finished"));
}

#[test]
fn a_failed_batch_names_its_failures() {
    // `t.sh` prints `FAIL <name>` for names listed in `bad` and exits with the code in `code`,
    // or exits 7 without printing anything while `broken` exists. It prints `STOP` while `stop`
    // exists.
    let pkg = |name: &str| {
        format!(
            "[task.test]\ndir = '//'\nrun = [['sh', 't.sh', 'solo', '{name}']]\ninputs = ['src/**']\n\
             batch = {{ group = 't', run = ['sh', 't.sh'], each = ['{name}'], id = '{name}', \
             failed = {{ pattern = '^FAIL (\\S+)$', exit = [3], stopped = '^STOP$' }} }}\n"
        )
    };
    let script = "echo \"$*\" >> calls\n[ -f broken ] && exit 7\ncode=0\n[ -f stop ] && echo STOP\nfor x in \"$@\"; do grep -qx \"$x\" bad && { echo \"FAIL $x\"; code=$(cat code); }; done\nexit $code\n";
    let p = Project::new(&[
        ("giant.toml", ""),
        ("t.sh", script),
        ("bad", "b\n"),
        ("code", "3"),
        ("a/giant.toml", &pkg("a")),
        ("b/giant.toml", &pkg("b")),
        ("c/giant.toml", &pkg("c")),
        ("a/src/x", "1"),
        ("b/src/x", "1"),
        ("c/src/x", "1"),
    ]);
    let calls = || {
        let c = p.read("calls");
        fs::remove_file(p.root().join("calls")).unwrap();
        c
    };
    // The output names b, so b fails and the others pass without running again.
    let out = p.run(&["//...:test"]);
    assert_eq!(out.code, 3, "{}", out.all());
    assert_eq!(calls(), "a b c\n");
    assert!(out.stderr.contains("b:test exited with code 3"), "{}", out.stderr);
    p.write("bad", "");
    p.run(&["//...:test"]).ok();
    assert_eq!(calls(), "solo b\n", "a and c passed in the batch");
    // With an exit code that isn't listed, the tasks after c may not have run: c fails, and
    // the rest run again together.
    p.write("bad", "c\n");
    p.write("code", "5");
    for t in ["a", "b", "c"] {
        p.write(&format!("{t}/src/x"), "2");
    }
    assert_eq!(p.run(&["//...:test"]).code, 5);
    assert_eq!(calls(), "a b c\na b\n");
    // A listed exit code, but a line says the tool stopped early: the rest run again together.
    p.write("bad", "a\n");
    p.write("code", "3");
    p.write("stop", "");
    for t in ["a", "b", "c"] {
        p.write(&format!("{t}/src/x"), "s");
    }
    assert_eq!(p.run(&["//...:test"]).code, 3);
    assert_eq!(calls(), "a b c\nb c\n");
    fs::remove_file(p.root().join("stop")).unwrap();
    // Output that names no task: run each alone.
    p.write("broken", "");
    p.write("bad", "");
    for t in ["a", "b", "c"] {
        p.write(&format!("{t}/src/x"), "3");
    }
    assert_eq!(p.run(&["//...:test"]).code, 7);
    let reruns = calls();
    let mut lines: Vec<_> = reruns.lines().collect();
    lines[1..].sort();
    assert_eq!(lines, ["a b c", "solo a", "solo b", "solo c"]);
}

#[test]
fn a_batch_failed_pattern_needs_an_id_and_a_capture() {
    let task = |batch: &str| {
        format!("[task.t]\nrun = 'true'\ninputs = []\nbatch = {{ group = 'g', run = ['true'], each = [], {batch} }}\n")
    };
    let err = |batch: &str| Project::new(&[("giant.toml", &task(batch))]).run(&["t"]).stderr;
    assert!(err("failed = { pattern = '(x)' }").contains("`batch.failed` needs an `id`"));
    assert!(err("id = 't', failed = { pattern = 'x' }").contains("needs a group capturing the `id`"));
    assert!(err("id = 't', failed = { pattern = '(' }").contains("`batch.failed` pattern"));
    Project::new(&[("giant.toml", &task("id = 't', failed = { pattern = '(x)', exit = [1] }"))]).run(&["t"]).ok();
}

#[test]
fn go_binaries_of_a_module_build_as_one_command() {
    if !std::env::split_paths(&std::env::var_os("PATH").unwrap()).any(|d| d.join("go").is_file()) {
        eprintln!("skipped: no go on PATH");
        return;
    }
    let main = |v: &str| {
        format!(
            "package main\nimport (\"fmt\"; \"example.com/m/lib\")\nfunc main() {{ fmt.Println(lib.V, \"{v}\") }}\n"
        )
    };
    let p = Project::new(&[
        ("giant.toml", "[task.bins]\ndeps = ['//cmd/a:a', '//cmd/b:b']\n"),
        ("go.mod", "module example.com/m\ngo 1.22\n"),
        ("lib/lib.go", "package lib\nconst V = \"one\"\n"),
        ("cmd/a/giant.toml", "[task.a]\nrule = 'go_binary'\n"),
        ("cmd/a/main.go", &main("a")),
        ("cmd/b/giant.toml", "[task.b]\nrule = 'go_binary'\n"),
        ("cmd/b/main.go", &main("b")),
    ]);
    let commands = || -> Vec<String> {
        let out = Run::from(p.cmd(&["--events", "-", "bins"]).env("CGO_ENABLED", "0").output().unwrap()).ok();
        out.stdout
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|e| e["event"] == "command")
            .map(|e| e["command"].as_str().unwrap().to_string())
            .collect()
    };
    let run = |bin: &str| String::from_utf8(Command::new(p.root().join(bin)).output().unwrap().stdout).unwrap();
    // One go build for both, each binary in its own package's bin/.
    let batch = commands();
    assert!(batch.len() == 1 && batch[0].ends_with(" sh ./cmd/a ./cmd/b"), "{batch:?}");
    assert_eq!(run("cmd/a/bin/a"), "one a\n");
    assert_eq!(run("cmd/b/bin/b"), "one b\n");
    fs::remove_dir_all(p.root().join("cmd/a/bin")).unwrap();
    assert!(commands().is_empty(), "restored from the cache");
    assert_eq!(run("cmd/a/bin/a"), "one a\n");
    // One changed: its own command.
    p.write("cmd/b/main.go", &main("b2"));
    assert_eq!(commands(), ["go build -o cmd/b/bin/b ./cmd/b"]);
    assert_eq!(run("cmd/b/bin/b"), "one b2\n");
}

#[test]
fn node_scripts_are_cached_on_their_package_and_local_deps() {
    let pkg = |name: &str, extra: &str| {
        format!(
            r#"{{"name": "{name}", "main": "dist/index.js", "scripts": {{"build": "b", "test": "t", "dev": "d", "lint:fix": "f"}}{extra}}}"#
        )
    };
    // The fake pnpm records the script it runs, and a build writes dist/.
    let fake = "#!/bin/sh\necho \"${PWD##*/} $2\" >> \"$GIANT_ROOT/calls\"\n[ \"$2\" = build ] && mkdir -p dist && echo built > dist/index.js\nexit 0\n";
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("pnpm-lock.yaml", ""),
        (".gitignore", "dist\n"),
        ("tsconfig.base.json", "{}"),
        ("README.md", ""),
        ("lib/package.json", &pkg("lib", r#", "types": "types/index.d.ts""#)),
        // Committed, so source rather than build output.
        ("lib/types/index.d.ts", ""),
        // Ignored, so still output even though it exists already.
        ("lib/dist/old.js", ""),
        ("lib/src/a.js", "1"),
        ("app/package.json", &pkg("app", r#", "dependencies": {"lib": "workspace:*"}"#)),
        ("app/src/a.js", "1"),
        ("bin/pnpm", fake),
    ]);
    let bin = p.root().join("bin");
    fs::set_permissions(bin.join("pnpm"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |args: &[&str]| Run::from(p.cmd(args).env("PATH", &path).output().unwrap()).ok();
    let calls = || {
        let c = fs::read_to_string(p.root().join("calls")).unwrap_or_default();
        let _ = fs::remove_file(p.root().join("calls"));
        c
    };
    run(&["init", "node"]);
    let toml = p.read("app/giant.toml");
    assert!(toml.contains("[task.build]\nrule = \"node_script\"\noutputs = [\"dist\"]"), "{toml}");
    assert!(toml.contains("[task.test]\nrule = \"node_script\""), "{toml}");
    assert!(p.read("lib/giant.toml").contains("outputs = [\"dist\"]\n"), "{}", p.read("lib/giant.toml"));
    assert!(toml.contains("dev = \"pnpm run dev\"") && toml.contains("lint-fix = \"pnpm run lint:fix\""), "{toml}");
    // app's test runs after lib's build, and both are cached.
    run(&["//app:test"]);
    assert_eq!(calls(), "lib build\napp test\n");
    run(&["//app:test"]);
    assert_eq!(calls(), "");
    // A change to lib reruns its build and app's test; one to app only app's test.
    p.write("lib/src/a.js", "2");
    run(&["//app:test"]);
    assert_eq!(calls(), "lib build\napp test\n");
    p.write("app/src/a.js", "2");
    run(&["//app:test"]);
    assert_eq!(calls(), "app test\n");
    // Shared config at the root reruns members; other root files don't.
    p.write("tsconfig.base.json", "{\"strict\": true}");
    run(&["//app:test"]);
    assert_eq!(calls(), "lib build\napp test\n");
    p.write("README.md", "docs");
    run(&["//app:test"]);
    assert_eq!(calls(), "");
    // A build's outputs come back from the cache.
    fs::remove_dir_all(p.root().join("lib/dist")).unwrap();
    run(&["//lib:build"]);
    assert_eq!(calls(), "");
    assert_eq!(p.read("lib/dist/index.js"), "built\n");
}

#[test]
fn node_discovery_keeps_to_workspace_members() {
    let scripts = r#"{"scripts": {"dev": "vite"}}"#;
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("pnpm-lock.yaml", ""),
        (
            "pnpm-workspace.yaml",
            "packages:\n  - 'apps/*'\n  - tools\n  - \"!**/fixtures/**\" # not ours\nonlyBuiltDependencies:\n  - esbuild\n",
        ),
        ("package.json", r#"{"name": "root"}"#),
        ("apps/web/package.json", scripts),
        ("apps/web/fixtures/f/package.json", scripts),
        ("templates/t/package.json", scripts),
        // A member that is a workspace of its own, with npm.
        ("tools/package.json", r#"{"workspaces": {"packages": ["cli"]}}"#),
        ("tools/package-lock.json", "{}"),
        ("tools/cli/package.json", scripts),
        ("tools/examples/e/package.json", scripts),
    ]);
    p.run(&["init", "node"]).ok();
    let found: Vec<_> = ["apps/web", "apps/web/fixtures/f", "templates/t", "tools/cli", "tools/examples/e"]
        .into_iter()
        .filter(|d| p.root().join(d).join("giant.toml").exists())
        .collect();
    assert_eq!(found, ["apps/web", "tools/cli"]);
}

#[test]
fn a_discoverer_error_names_the_file_without_a_traceback() {
    let p = Project::new(&[("giant.toml", "[workspace]\n"), ("web/package.json", "{ bad json")]);
    let out = p.run(&["init", "node"]);
    assert!(out.stderr.contains("web/package.json isn't valid JSON: key must be a string"), "{}", out.all());
    assert!(!out.stderr.contains("Traceback"), "{}", out.all());
}

#[test]
fn the_jobserver_is_a_named_pipe_unless_make_is_older_than_4_4() {
    // The task takes a token through the named pipe and gives it back.
    let toml = "[task]\nt = 'echo \"$MAKEFLAGS\"; f=\"${MAKEFLAGS##*fifo:}\"; [ \"$f\" = \"$MAKEFLAGS\" ] || { head -c1 \"$f\" >/dev/null && printf + > \"$f\" && echo took; }'\n";
    let p = Project::new(&[("giant.toml", toml), ("bin/make", "")]);
    let bin = p.root().join("bin");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let flags = |version: &str| {
        p.write("bin/make", &format!("#!/bin/sh\necho 'GNU Make {version}'\n"));
        fs::set_permissions(bin.join("make"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        Run::from(p.cmd(&["-j", "2", "t"]).env("PATH", &path).output().unwrap()).ok().stdout
    };
    let old = flags("4.3");
    assert!(old.contains("--jobserver-auth=") && !old.contains("fifo:"), "{old}");
    let new = flags("4.4.1");
    if cfg!(target_os = "linux") {
        assert!(new.contains("--jobserver-auth=fifo:") && new.contains("took"), "{new}");
    } else {
        // Only Linux reopens /dev/fd/R as the pipe itself; elsewhere it's read-only.
        assert!(new.contains("--jobserver-auth=") && !new.contains("fifo:"), "{new}");
    }
}

#[test]
fn init_discovers_cmake_projects() {
    let p = Project::new(&[
        ("CMakeLists.txt", "cmake_minimum_required(VERSION 3.20)\nproject(app CXX)\nadd_subdirectory(lib)\n"),
        // Part of the project above, so no tasks of its own.
        ("lib/CMakeLists.txt", "project(lib CXX)\nenable_testing()\nadd_test(NAME t COMMAND t)\n"),
        // An example inside the project: no tasks either.
        ("examples/demo/CMakeLists.txt", "project(demo C)\n"),
        // Not a project: no project() call.
        ("cmake/helpers/CMakeLists.txt", "set(X 1)\n"),
    ]);
    p.run(&["init", "cmake"]).ok();
    let root = p.read("giant.toml");
    assert!(root.contains("cmake -S . -B build && cmake --build build"), "{root}");
    assert!(
        root.contains("ctest --test-dir build --output-on-failure -j")
            && root.contains("$GIANT_JOBS")
            && root.contains("deps = [\"build\"]"),
        "{root}"
    );
    for dir in ["lib", "examples/demo", "cmake/helpers"] {
        assert!(!p.root().join(dir).join("giant.toml").exists(), "{dir}");
    }

    // Separate projects with nothing above them get tasks each; one without tests gets no `test`.
    let p = Project::new(&[
        ("svc/a/CMakeLists.txt", "project(a C)\ninclude(CTest)\n"),
        ("svc/b/CMakeLists.txt", "project(b C)\n"),
    ]);
    p.run(&["init", "cmake"]).ok();
    assert!(p.read("svc/a/giant.toml").contains("ctest"));
    let b = p.read("svc/b/giant.toml");
    assert!(b.contains("[task.build]") && !b.contains("ctest"), "{b}");
}

#[test]
fn init_discovers_meson_projects() {
    let p = Project::new(&[
        ("meson.build", "project('app', 'c')\nsubdir('lib')\n"),
        ("lib/meson.build", "test('unit', executable('u', 'u.c'))\n"),
        // A subproject (a wrap) is part of the project above, so no tasks of its own.
        ("subprojects/zlib/meson.build", "project('zlib', 'c')\ntest('z', find_program('true'))\n"),
        ("tools/gen/meson.build", "project('gen', 'c')\n"),
    ]);
    p.run(&["init", "meson"]).ok();
    let root = p.read("giant.toml");
    assert!(root.contains("[task.build]\nrule = \"meson_build\""), "{root}");
    assert!(root.contains("meson test -C build --no-rebuild") && root.contains("$GIANT_JOBS"), "{root}");
    assert!(root.contains("cpus = \"all\"") && root.contains("deps = [\"build\"]"), "{root}");
    for dir in ["lib", "subprojects/zlib", "tools/gen"] {
        assert!(!p.root().join(dir).join("giant.toml").exists(), "{dir}");
    }

    // Without test() calls there's no `test` task.
    let p = Project::new(&[("svc/meson.build", "project('svc', 'c')\n")]);
    p.run(&["init", "meson"]).ok();
    let svc = p.read("svc/giant.toml");
    assert!(svc.contains("[task.build]") && !svc.contains("meson test"), "{svc}");
}

#[test]
fn meson_builds_put_sccache_in_front_of_the_compilers_giant_was_given() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n[task.build]\nrule = \"meson_build\"\n"),
        (
            "bin/meson",
            "#!/bin/sh\n[ \"$1\" = setup ] && echo \"CC=${CC:-} CC_FOR_BUILD=${CC_FOR_BUILD:-} CXX=${CXX:-unset}\"\nexit 0\n",
        ),
    ]);
    let bin = p.root().join("bin");
    fs::set_permissions(bin.join("meson"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |port: Option<&str>| {
        let mut cmd = p.cmd(&["build"]);
        cmd.env("PATH", &path)
            .env("CC", "gcc")
            .env("CC_FOR_BUILD", "gcc")
            .env_remove("CXX")
            .env_remove("CXX_FOR_BUILD");
        match port {
            Some(port) => cmd.env("SCCACHE_SERVER_PORT", port),
            None => cmd.env_remove("SCCACHE_SERVER_PORT"),
        };
        Run::from(cmd.output().unwrap()).ok().stdout
    };
    // Nix's Meson reads CC_FOR_BUILD before CC, so both get it; an unset CXX stays unset.
    assert!(run(Some("4226")).contains("CC=sccache gcc CC_FOR_BUILD=sccache gcc CXX=unset"));
    // Without giant's sccache server, the compilers are left alone.
    assert!(run(None).contains("CC=gcc CC_FOR_BUILD=gcc CXX=unset"));
}

#[test]
fn init_adds_a_root_test_running_every_package_s() {
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("pnpm-lock.yaml", ""),
        ("web/package.json", r#"{"scripts": {"test": "vitest"}}"#),
        ("native/CMakeLists.txt", "project(n C)\nenable_testing()\n"),
    ]);
    p.run(&["init", "node", "cmake"]).ok();
    let root = p.read("giant.toml");
    assert!(root.contains("[task.test]") && root.contains("deps = [\"//...:test\"]"), "{root}");
    assert!(root.contains("Run every package's tests") && !root.contains("[task.lint]"), "{root}");

    // A root with a test of its own keeps it.
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("CMakeLists.txt", "project(r C)\ninclude(CTest)\n"),
        ("pnpm-lock.yaml", ""),
        ("web/package.json", r#"{"scripts": {"test": "vitest"}}"#),
    ]);
    p.run(&["init", "node", "cmake"]).ok();
    assert!(p.read("giant.toml").contains("ctest"), "{}", p.read("giant.toml"));
}

#[test]
fn python_projects_get_cached_checks_run_with_their_package_manager() {
    let fake = "#!/bin/sh\necho \"${PWD##*/} $*\" >> \"$GIANT_ROOT/calls\"\n";
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        (
            "pyproject.toml",
            "[project]\nname = \"app\"\ndependencies = [\"Core[cli]>=1\"]\n\n[tool.uv.workspace]\nmembers = [\"packages/*\"]\n\n[tool.ruff]\nline-length = 100\n\n[tool.mypy]\nstrict = true\n\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n",
        ),
        ("uv.lock", ""),
        ("tests/test_app.py", ""),
        (
            "packages/core/pyproject.toml",
            "[project]\nname = \"core\"\ndependencies = [\"util_lib\"]\n\n[dependency-groups]\ndev = [\"pytest\"]\n",
        ),
        ("packages/core/tests/test_core.py", ""),
        ("packages/util/pyproject.toml", "[project]\nname = \"util-lib\"\n"),
        ("packages/other/pyproject.toml", "[project]\nname = \"other\"\n\n[tool.pytest.ini_options]\n"),
        ("packages/other/test_other.py", ""),
        // A test fixture inside a project gets nothing.
        ("tests/fixtures/sample/pyproject.toml", "[project]\nname = \"sample\"\n[tool.pytest.ini_options]\n"),
        ("bin/uv", fake),
        ("bin/ruff", fake),
    ]);
    let bin = p.root().join("bin");
    for tool in ["uv", "ruff"] {
        fs::set_permissions(bin.join(tool), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |args: &[&str]| Run::from(p.cmd(args).env("PATH", &path).output().unwrap()).ok();
    let calls = || {
        let c = fs::read_to_string(p.root().join("calls")).unwrap_or_default();
        let _ = fs::remove_file(p.root().join("calls"));
        c
    };
    run(&["init", "python"]);
    let root = p.read("giant.toml");
    for tool in ["pytest", "ruff check", "mypy ."] {
        assert!(root.contains(&format!("rule = \"python_tool\"\ntool = \"{tool}\"")), "{tool}: {root}");
    }
    let core = p.read("packages/core/giant.toml");
    assert!(core.contains("[task.test]") && !core.contains("[task.lint]"), "{core}");
    assert!(!p.root().join("packages/util/giant.toml").exists());
    assert!(!p.root().join("tests/fixtures/sample/giant.toml").exists());

    run(&["//packages/core:test"]);
    assert_eq!(calls(), "core run pytest\n");
    run(&["//packages/core:test"]);
    assert_eq!(calls(), "", "cached");
    // Nothing ignores them here, but bytecode and virtualenvs aren't inputs.
    for f in ["packages/core/__pycache__/a.pyc", "packages/core/.venv/lib/b.py"] {
        p.write(f, "1");
    }
    run(&["//packages/core:test"]);
    assert_eq!(calls(), "", "still cached");
    // core depends on util-lib (names compare normalized), so a change there reruns it.
    fs::write(p.root().join("packages/util/x.py"), "1").unwrap();
    run(&["//packages/core:test"]);
    assert_eq!(calls(), "core run pytest\n");
    fs::write(p.root().join("packages/other/x.py"), "1").unwrap();
    run(&["//packages/core:test"]);
    assert_eq!(calls(), "", "other isn't a dependency");
    // ruff is configured but not a dependency (it comes from pre-commit, say), so it runs from the PATH.
    run(&["lint"]);
    let c = calls();
    assert!(c.ends_with(" check\n") && !c.contains(" run "), "{c}");

    // Poetry's lock picks poetry; a project with no lock runs the tools as they are.
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        (
            "svc/pyproject.toml",
            "[tool.poetry]\nname = \"svc\"\n\n[tool.poetry.group.dev.dependencies]\npytest = \"*\"\nruff = \"*\"\n",
        ),
        ("svc/poetry.lock", ""),
        ("svc/tests/test_svc.py", ""),
        ("plain/pyproject.toml", "[project]\nname = \"plain\"\n"),
        ("plain/requirements-dev.txt", "pytest\n"),
        ("plain/tests/test_plain.py", ""),
    ]);
    p.run(&["init", "python"]).ok();
    let svc = p.read("svc/giant.toml");
    assert!(svc.contains("tool = \"pytest\"") && svc.contains("tool = \"ruff check\""), "{svc}");
    assert!(p.read("plain/giant.toml").contains("tool = \"pytest\""));

    // A new workspace gets the cached test too.
    let p =
        Project::new(&[("pyproject.toml", "[project]\nname = \"a\"\n[tool.pytest.ini_options]\n"), ("test_a.py", "")]);
    p.run(&["init", "python"]).ok();
    assert!(p.read("giant.toml").contains("[task.test]\nrule = \"python_tool\""), "{}", p.read("giant.toml"));
    assert!(!p.read("giant.toml").contains("hello"));
}

#[test]
fn pushed_images_are_cached_on_their_build_context() {
    let record = "#!/bin/sh\necho \"${0##*/} $*\" >> \"$GIANT_ROOT/calls\"\n";
    let skopeo = "#!/bin/sh\necho \"skopeo $*\" >> \"$GIANT_ROOT/calls\"\ntest -e \"$GIANT_ROOT/hit\"\n";
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        (
            "api/giant.toml",
            "[task.image]\nrule = \"container_image\"\nimage = \"api\"\npush = \"reg.example.com/api\"\n",
        ),
        ("api/Dockerfile", "FROM scratch\nCOPY . /\n"),
        ("api/.dockerignore", "# local only\nnotes\n*.log\n"),
        ("api/main.py", "1"),
        ("bin/podman", record),
        ("bin/skopeo", skopeo),
    ]);
    for tool in ["podman", "skopeo"] {
        fs::set_permissions(p.root().join("bin").join(tool), std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
    }
    let path = only_on_path(&p, "bin");
    let run = || Run::from(p.cmd(&["//api:image"]).env("PATH", &path).output().unwrap()).ok();
    let calls = || {
        let c = fs::read_to_string(p.root().join("calls")).unwrap_or_default();
        let _ = fs::remove_file(p.root().join("calls"));
        c
    };

    run();
    let c = calls();
    let lines: Vec<&str> = c.lines().collect();
    let key = lines[0].strip_prefix("skopeo inspect --raw docker://reg.example.com/api:").expect(&c);
    assert_eq!(
        lines[1..],
        [
            format!("podman build -f Dockerfile -t api -t reg.example.com/api:{key} ."),
            format!("podman push reg.example.com/api:{key}")
        ]
    );
    run();
    assert_eq!(calls(), "", "cached");
    // What .dockerignore leaves out of the build context isn't an input.
    p.write("api/notes/todo", "x");
    p.write("api/debug.log", "x");
    run();
    assert_eq!(calls(), "");
    p.write("api/main.py", "2");
    run();
    assert!(calls().contains("podman push"));

    // A machine with an empty cache asks the registry, which has it.
    fs::remove_dir_all(&p.cache).and(fs::remove_dir_all(p.root().join(".giant"))).unwrap();
    p.write("hit", "");
    run();
    let c = calls();
    assert!(c.starts_with("skopeo inspect") && c.lines().count() == 1, "{c}");
}

#[test]
fn gradle_builds_share_giant_s_cache_server() {
    // The fake wrapper records its arguments and the build cache the init script would set.
    let gradlew = "#!/bin/sh\necho \"gradlew $*\" >> \"$GIANT_ROOT/calls\"\n\
                   for a; do case $a in *.gradle) grep -o 'gradle/' \"$a\" >> \"$GIANT_ROOT/calls\";; esac; done\n";
    let p = Project::new(&[
        ("giant.toml", "[workspace]\n"),
        ("settings.gradle.kts", "rootProject.name = \"shop\"\ninclude(\"app\", \"lib\")\n"),
        ("app/build.gradle.kts", "plugins { application }\n"),
        ("lib/build.gradle.kts", "plugins { `java-library` }\n"),
        ("gradlew", gradlew),
        // Inside the root build, so part of it.
        ("buildSrc/build.gradle.kts", "plugins { `kotlin-dsl` }\n"),
    ]);
    fs::set_permissions(p.root().join("gradlew"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    p.run(&["init", "gradle"]).ok();
    let root = p.read("giant.toml");
    assert!(root.contains("[task.build]\nrule = \"gradle_task\"\ntasks = \"assemble\""), "{root}");
    assert!(root.contains("[task.test]\nrule = \"gradle_task\""), "{root}");
    for dir in ["app", "lib", "buildSrc"] {
        assert!(!p.root().join(dir).join("giant.toml").exists(), "{dir}");
    }

    let calls = || {
        let c = fs::read_to_string(p.root().join("calls")).unwrap_or_default();
        let _ = fs::remove_file(p.root().join("calls"));
        c
    };
    p.run(&["-j3", "build"]).ok();
    assert_eq!(calls(), "gradlew --max-workers=3 assemble\n");
    // With compilers shared, Gradle's build cache goes to giant's server too.
    p.write("giant.toml", &format!("{root}\n[workspace.cache]\nremote = 'http://127.0.0.1:1'\ncompilers = true\n"));
    p.run(&["-j3", "build"]).ok();
    let c = calls();
    assert!(
        c.starts_with("gradlew --init-script ") && c.contains("--build-cache --max-workers=3 assemble\ngradle/\n"),
        "{c}"
    );

    // Builds side by side each get tasks.
    let p = Project::new(&[("android/settings.gradle", ""), ("backend/build.gradle.kts", "")]);
    p.run(&["init", "gradle"]).ok();
    assert!(p.read("android/giant.toml").contains("[task.test]"));
    assert!(p.read("backend/giant.toml").contains("[task.build]"));
}

#[test]
fn verify_reruns_cached_tasks_and_catches_undeclared_inputs() {
    let p = Project::new(&[
        ("giant.toml", "[task.gen]\nrun = 'cat src/a hidden > out'\ninputs = ['src/**']\noutputs = ['out']\n"),
        ("src/a", "a\n"),
        ("hidden", "1\n"),
    ]);
    p.run(&["gen"]).ok();
    // `hidden` isn't an input, so changing it leaves a stale hit.
    p.write("hidden", "2\n");
    assert!(p.run(&["gen"]).ok().all().contains("up to date"));
    assert_eq!(p.read("out"), "a\n1\n");
    // --verify runs it anyway and finds the outputs differ.
    let out = p.run(&["--verify", "gen"]);
    assert_ne!(out.code, 0, "{}", out.all());
    assert!(out.all().contains("out") && out.all().contains("differ"), "{}", out.all());
    assert_eq!(p.read("out"), "a\n2\n");
    // The fresh result replaced the stale one, so the next check passes.
    let out = p.run(&["--verify", "gen"]);
    assert_eq!(out.code, 0, "{}", out.all());
}

#[test]
fn piped_tools_color_when_giant_does() {
    let p = Project::new(&[(
        "giant.toml",
        "[task.show]\nrun = 'echo \"[${CARGO_TERM_COLOR-}][${FORCE_COLOR-}]\"'\ninputs = []\n",
    )]);
    let colored = |c: &mut Command| {
        c.env_remove("NO_COLOR").env_remove("CARGO_TERM_COLOR").env_remove("FORCE_COLOR").env("CLICOLOR_FORCE", "1");
    };
    let mut c = p.cmd(&["show"]);
    colored(&mut c);
    let out = Run::from(c.output().unwrap()).ok();
    assert!(out.stdout.contains("[always][1]"), "{}", out.all());
    let out =
        Run::from(p.cmd(&["-f", "show"]).env_remove("CARGO_TERM_COLOR").env_remove("FORCE_COLOR").output().unwrap())
            .ok();
    assert!(out.stdout.contains("[][]"), "{}", out.all());
    // A setting of its own wins.
    let mut c = p.cmd(&["-f", "show"]);
    colored(&mut c);
    let out = Run::from(c.env("CARGO_TERM_COLOR", "never").output().unwrap()).ok();
    assert!(out.stdout.contains("[never][1]"), "{}", out.all());
    // So does a task's, and its NO_COLOR turns the rest off.
    let p = Project::new(&[(
        "giant.toml",
        "[task.own]\nrun = 'echo \"[${CARGO_TERM_COLOR-}][${FORCE_COLOR-}]\"'\ninputs = []\nenv = { CARGO_TERM_COLOR = 'never' }\n\
         [task.none]\nrun = 'echo \"[${CARGO_TERM_COLOR-}][${FORCE_COLOR-}]\"'\ninputs = []\nenv = { NO_COLOR = '1' }\n",
    )]);
    for (task, want) in [("own", "[never][1]"), ("none", "[][]")] {
        let mut c = p.cmd(&[task]);
        colored(&mut c);
        let out = Run::from(c.output().unwrap()).ok();
        assert!(out.stdout.contains(want), "{task}: {}", out.all());
    }
}

#[test]
fn colors_are_stripped_where_giant_shows_none() {
    let p =
        Project::new(&[("giant.toml", "[task.red]\nrun = \"printf '\\\\033[31mred\\\\033[0m\\\\n'\"\ninputs = []\n")]);
    let out = Run::from(p.cmd(&["red"]).output().unwrap()).ok();
    assert!(out.stdout.contains("red") && !out.all().contains('\x1b'), "{:?}", out.all());
    let mut c = p.cmd(&["-f", "red"]);
    c.env_remove("NO_COLOR").env("CLICOLOR_FORCE", "1");
    let out = Run::from(c.output().unwrap()).ok();
    assert!(out.stdout.contains("\x1b[31mred"), "{:?}", out.all());
    let log = Run::from(p.cmd(&["log", "red"]).output().unwrap()).ok();
    assert!(log.stdout.contains("red") && !log.stdout.contains('\x1b'), "{:?}", log.all());
}

#[test]
fn cargo_binaries_batch_by_profile_target_and_subcommand() {
    let host = String::from_utf8(Command::new("rustc").arg("-vV").output().unwrap().stdout).unwrap();
    let host = host.lines().find_map(|l| l.strip_prefix("host: ")).unwrap().to_string();
    let manifest = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
        (".cargo/config.toml", "[alias]\nmybuild = \"build\"\n"),
        ("giant.toml", "[task.all]\ndeps = ['//a:bin', '//b:bin', '//b:dev', '//b:host']\n"),
        ("a/Cargo.toml", &manifest("a")),
        ("a/src/main.rs", "fn main() {}\n"),
        ("a/giant.toml", "[task.bin]\nrule = 'cargo_binary'\ncrate = 'a'\n"),
        ("b/Cargo.toml", &format!("{}[[bin]]\nname = \"b-tool\"\npath = \"src/main.rs\"\n", manifest("b"))),
        ("b/src/main.rs", "fn main() {}\n"),
        (
            "b/giant.toml",
            &format!(
                "[task.bin]\nrule = 'cargo_binary'\ncrate = 'b'\nbin = 'b-tool'\n\
                 [task.dev]\nrule = 'cargo_binary'\ncrate = 'b'\nbin = 'b-tool'\nprofile = 'dev'\n\
                 [task.host]\nrule = 'cargo_binary'\ncrate = 'b'\nbin = 'b-tool'\ntarget = '{host}'\nsubcommand = 'mybuild'\n"
            ),
        ),
    ]);
    let commands = |args: &[&str]| -> Vec<String> {
        let out = p.run(&[&["--events", "-"], args].concat()).ok();
        let mut c: Vec<String> = out
            .stdout
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|e| e["event"] == "command")
            .map(|e| e["command"].as_str().unwrap().to_string())
            .collect();
        c.sort();
        c
    };
    assert_eq!(
        commands(&["all"]),
        [
            "cargo build --release -p a --bin a -p b --bin b-tool --keep-going".to_string(),
            "cargo build -p b --bin b-tool --keep-going".into(),
            format!(
                "cargo mybuild --release --target {host} --target-dir target/build-{host} -p b --bin b-tool --keep-going"
            ),
        ]
    );
    for bin in [
        "target/release/a",
        "target/release/b-tool",
        "target/debug/b-tool",
        &format!("target/build-{host}/{host}/release/b-tool"),
    ] {
        assert!(p.root().join(bin).is_file(), "{bin}");
    }
    assert!(commands(&["all"]).is_empty(), "all cached");
    // A binary that's gone comes back from the cache.
    std::fs::remove_file(p.root().join("target/release/a")).unwrap();
    assert!(commands(&["//a:bin"]).is_empty());
    assert!(p.root().join("target/release/a").is_file());
    // A build error fails its binary alone: the other one in the batch is built and cached.
    p.write("a/src/main.rs", "fn main() { let _: u8 = \"\"; }\n");
    p.write("b/src/main.rs", "fn main() { println!(); }\n");
    let out = p.run(&["//...:bin"]);
    assert_ne!(out.code, 0);
    assert!(out.stderr.contains("✗ a:bin") && !out.stderr.contains("✗ b:bin"), "{}", out.stderr);
    assert!(commands(&["//b:bin"]).is_empty(), "b was built in the batch");
}

#[test]
fn cargo_crates_declare_environment_variables_they_read() {
    let tasks = |name: &str| format!("[task.test]\nrule = 'cargo_test'\ncrate = '{name}'\n");
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
        ("giant.toml", ""),
        // a bakes in a variable, so it declares it, and b, built on a, gets it too.
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [package.metadata.giant]\nenv = [\"GREETING\"]\n",
        ),
        ("a/src/lib.rs", "pub const GREETING: Option<&str> = option_env!(\"GREETING\");\n"),
        ("a/giant.toml", &tasks("a")),
        (
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\na = { path = \"../a\" }\n",
        ),
        ("b/src/lib.rs", "#[test]\nfn greets() {\n    assert_eq!(a::GREETING, Some(\"hi\"));\n}\n"),
        ("b/giant.toml", &tasks("b")),
    ]);
    let run = |greeting: &str| Run::from(p.cmd(&["//...:test"]).env("GREETING", greeting).output().unwrap());
    run("hi").ok();
    assert!(run("hi").ok().all().contains("up to date"));
    let out = run("bye");
    assert_ne!(out.code, 0, "b sees the new greeting: {}", out.all());
    assert!(out.all().contains("✗ b:test"), "{}", out.all());
}

#[test]
fn cargo_tasks_key_on_the_environment_cargo_and_rustc_read() {
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
        ("giant.toml", ""),
        ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("a/src/lib.rs", "#[test]\nfn ok() {}\n"),
        ("a/giant.toml", "[task.test]\nrule = 'cargo_test'\ncrate = 'a'\n"),
    ]);
    let run = |vars: &[(&str, &str)]| {
        let mut cmd = p.cmd(&["//a:test"]);
        for v in ["RUSTFLAGS", "CARGO_PROFILE_DEV_DEBUG", "CC_wasm32_unknown_unknown", "UNRELATED"] {
            cmd.env_remove(v);
        }
        Run::from(cmd.envs(vars.iter().copied()).output().unwrap()).ok()
    };
    run(&[]);
    run(&[]); // the first run writes Cargo.lock, an input
    let o = run(&[("UNRELATED", "1")]);
    assert!(o.all().contains("up to date"), "{}\n{}", o.all(), p.run(&["why", "//a:test"]).all());
    for var in [("RUSTFLAGS", "--cfg x"), ("CARGO_PROFILE_DEV_DEBUG", "0"), ("CC_wasm32_unknown_unknown", "clang")] {
        let out = run(&[var]);
        assert!(!out.all().contains("up to date"), "{} counts: {}", var.0, out.all());
    }
}

#[test]
fn zigbuild_commands_each_get_their_own_cache_dir() {
    // cargo-zigbuild races on a shared cache dir. The build script records the one it got.
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
        (".cargo/config.toml", "[alias]\nzigbuild = \"build\"\n"),
        ("giant.toml", "[task.all]\ndeps = ['//a:release', '//a:dev']\n"),
        ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("a/src/main.rs", "fn main() {}\n"),
        (
            "a/build.rs",
            "fn main() {\n    let dir = std::env::var(\"CARGO_ZIGBUILD_CACHE_DIR\").unwrap();\n    \
             assert!(std::path::Path::new(&dir).is_dir());\n    \
             std::fs::write(format!(\"../zig-{}\", std::env::var(\"PROFILE\").unwrap()), dir).unwrap();\n}\n",
        ),
        (
            "a/giant.toml",
            "[task.release]\nrule = 'cargo_binary'\nsubcommand = 'zigbuild'\ncrate = 'a'\n\
             [task.dev]\nrule = 'cargo_binary'\nsubcommand = 'zigbuild'\ncrate = 'a'\nprofile = 'dev'\n",
        ),
    ]);
    p.run(&["all"]).ok();
    let (release, dev) = (p.read("zig-release"), p.read("zig-debug"));
    assert_ne!(release, dev);
    assert!(!std::path::Path::new(&release).exists(), "removed after the build");
}

#[test]
fn cargo_tasks_key_on_rustc() {
    let real = String::from_utf8(Command::new("sh").args(["-c", "command -v rustc"]).output().unwrap().stdout).unwrap();
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
        ("giant.toml", ""),
        ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("a/src/lib.rs", "#[test]\nfn ok() {}\n"),
        ("a/giant.toml", "[task.test]\nrule = 'cargo_test'\ncrate = 'a'\n"),
        ("extra", "patch: 1\n"),
    ]);
    // A rustc that reports a different build when `extra` changes.
    let extra = p.root().join("extra");
    p.write(
        "bin/rustc",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = -vV ]; then {} -vV; cat {}; else exec {} \"$@\"; fi\n",
            real.trim(),
            extra.display(),
            real.trim()
        ),
    );
    Command::new("chmod").arg("+x").arg(p.root().join("bin/rustc")).status().unwrap();
    let path = format!("{}:{}", p.root().join("bin").display(), std::env::var("PATH").unwrap());
    let run = || Run::from(p.cmd(&["//a:test"]).env("PATH", &path).output().unwrap()).ok();
    run();
    run(); // the first run writes Cargo.lock, an input
    assert!(run().all().contains("up to date"));
    p.write("extra", "patch: 2\n");
    let out = run();
    assert!(!out.all().contains("up to date"), "{}", out.all());
}

#[test]
fn crates_of_one_cargo_workspace_share_one_cargo_metadata() {
    let real = String::from_utf8(Command::new("sh").args(["-c", "command -v cargo"]).output().unwrap().stdout).unwrap();
    let p = Project::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
        ("giant.toml", ""),
        ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("a/src/lib.rs", ""),
        ("a/giant.toml", "[task.lint]\nrule = 'cargo_clippy'\ncrate = 'a'\n"),
        ("b/Cargo.toml", "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("b/src/lib.rs", ""),
        ("b/giant.toml", "[task.lint]\nrule = 'cargo_clippy'\ncrate = 'b'\n"),
    ]);
    // Real workspaces commit Cargo.lock; without one, the first `cargo metadata` writes it.
    Command::new("cargo").arg("generate-lockfile").current_dir(p.root()).status().unwrap();
    let log = p.root().join("metadata.log");
    p.write(
        "bin/cargo",
        &format!(
            "#!/bin/sh\n[ \"$1\" = metadata ] && echo \"$PWD $*\" >> {}\nexec {} \"$@\"\n",
            log.display(),
            real.trim()
        ),
    );
    Command::new("chmod").arg("+x").arg(p.root().join("bin/cargo")).status().unwrap();
    let path = format!("{}:{}", p.root().join("bin").display(), std::env::var("PATH").unwrap());
    Run::from(p.cmd(&["-n", "//a:lint", "//b:lint"]).env("PATH", &path).output().unwrap()).ok();
    let calls = std::fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().filter(|l| !l.contains("--no-deps")).count(), 1, "{calls}");
}

#[test]
fn ci_streams_task_output_instead_of_the_live_status() {
    // Some CI runners give steps a terminal, but their logs keep every redraw.
    if !cfg!(target_os = "linux") || Command::new("script").arg("--version").output().is_err() {
        return;
    }
    let p = Project::new(&[(
        "giant.toml",
        "[task.a]\nrun = 'sleep 0.3; echo from-a'\n[task.b]\nrun = 'sleep 0.3; echo from-b'\n[task.all]\ndeps = ['a', 'b']\n",
    )]);
    let in_terminal = |ci: Option<&str>| {
        let line = format!("{} all", env!("CARGO_BIN_EXE_giant"));
        let mut cmd = Command::new("script");
        cmd.args(["-qec", &line, "/dev/null"]).current_dir(p.root()).env_remove("CI");
        if let Some(v) = ci {
            cmd.env("CI", v);
        }
        String::from_utf8_lossy(&cmd.output().unwrap().stdout).into_owned()
    };
    assert!(in_terminal(None).contains(" running"), "the live status shows on a terminal");
    let ci = in_terminal(Some("true"));
    assert!(!ci.contains("\x1b[J"), "no redraws: {ci:?}");
    assert!(ci.contains("from-a") && ci.contains("from-b"), "{ci:?}");
}

#[test]
fn streamed_output_shows_progress_as_tasks_finish() {
    let p = Project::new(&[(
        "giant.toml",
        "[task.a]\nrun = 'echo a'\n[task.b]\nrun = 'sleep 0.2; echo b'\n[task.all]\ndeps = ['a', 'b']\n",
    )]);
    let out = p.run(&["all"]).ok();
    // The first line says planning is over, before any task has finished.
    assert!(out.stderr.starts_with("⋯ 0/2 done\n"), "{}", out.all());
    assert!(out.stderr.contains("1/2 done"), "{}", out.all());
    let quiet = Run::from(p.cmd(&["all"]).env("GIANT_NO_PROGRESS", "1").output().unwrap()).ok();
    assert!(!quiet.stderr.contains("1/2 done"), "{}", quiet.all());
    assert!(!p.run(&["--no-progress", "all"]).ok().stderr.contains("1/2 done"));
}
