# Built-in rules. Each takes a `ctx` and returns `task(...)`.
#
# ctx.name, ctx.package, ctx.attrs (the task's extra fields from giant.toml)
# ctx.read(path), ctx.exists(path), ctx.glob(include, exclude = [])
# ctx.env(name, default = ""), ctx.run(cmd, inputs = [], env = [], dir = ""), ctx.run_json(...)
# relpath(path): an absolute path as a package-relative (or //) path
# inside(path): whether an absolute path is inside the workspace

# Files cargo reads besides the crates' own, so changing them invalidates results.
_CARGO_CONFIG = ["Cargo.toml", ".cargo/config.toml", ".cargo/config", "rust-toolchain.toml", "rust-toolchain"]

def _cargo_metadata(ctx):
    return ctx.run_json(
        ["cargo", "metadata", "--format-version=1"],
        inputs = ["//**/Cargo.toml", "//**/Cargo.lock", "//**/.cargo/config.toml", "//**/.cargo/config"],
        env = ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_HOME"],
    )

def _parent(path):
    return path.rsplit("/", 1)[0] if "/" in path else ""

def _under(dir):
    return dir + "/**" if dir else "**"

def _cargo_closure(meta, crate):
    """Manifest directories of `crate` and every local crate it depends on."""
    by_id = {p["id"]: p for p in meta["packages"]}
    start = [p["id"] for p in meta["packages"] if p["name"] == crate and p["source"] == None]
    if not start:
        fail("no local crate named `{}` in this cargo workspace".format(crate))
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    seen = {}
    todo = list(start)
    for _ in range(len(by_id) + 1):
        if not todo:
            break
        next = []
        for id in todo:
            if id in seen or by_id[id]["source"] != None:
                continue
            seen[id] = True
            next.extend([d["pkg"] for d in nodes[id]["deps"]])
        todo = next
    return [_parent(by_id[id]["manifest_path"]) for id in sorted(seen.keys())]

def _cargo_inputs(meta, crate):
    inputs = [_under(relpath(d)) for d in _cargo_closure(meta, crate)]
    root = meta["workspace_root"]
    inputs.extend([relpath(root + "/" + f) for f in ["Cargo.lock"] + _CARGO_CONFIG])
    # Build output nested in a crate (a guest crate built by build.rs) isn't source.
    inputs.append("!//**/target/**")
    return inputs

def _profile(ctx):
    profile = ctx.attrs.get("profile", "release")
    if profile == "release":
        return (["--release"], "release")
    if profile in ("dev", "debug"):
        return ([], "debug")
    return (["--profile", profile], profile)

def cargo_binary(ctx):
    """Build a binary with cargo. attrs: crate, bin, profile (release)."""
    crate = ctx.attrs.get("crate", ctx.name)
    bin = ctx.attrs.get("bin", crate)
    flags, dir = _profile(ctx)
    meta = _cargo_metadata(ctx)
    if not [t for p in meta["packages"] if p["name"] == crate for t in p["targets"] if t["name"] == bin and "bin" in t["kind"]]:
        fail("crate `{}` has no binary `{}`".format(crate, bin))
    target = meta["target_directory"]
    if not inside(target):
        fail("cargo's target directory {} is outside the workspace, so giant can't cache its binaries; use a `run` task instead".format(target))
    out = target + "/" + dir + "/" + bin
    return task(
        description = "cargo build {} ({})".format(bin, dir),
        run = [["cargo", "build"] + flags + ["-p", crate, "--bin", bin]],
        inputs = _cargo_inputs(meta, crate),
        outputs = [relpath(out)],
        depfile = relpath(out + ".d"),
    )

def _cargo_batched(ctx, cmd, after = [], config = [], failed = None):
    """`cmd -p crate after`, run from the cargo workspace root, so the crates that
    miss the cache together share one cargo command. config: files at that root it
    reads. failed: how the output names a failing crate, as `batch.failed`."""
    crate = ctx.attrs.get("crate", ctx.name)
    meta = _cargo_metadata(ctx)
    root = meta["workspace_root"]
    batch = {"group": " ".join(cmd), "run": cmd, "each": ["-p", crate], "after": after}
    if failed:
        batch.update(id = crate, failed = failed)
    return task(
        description = " ".join(cmd + ["-p", crate]),
        run = [cmd + ["-p", crate] + after],
        dir = relpath(root),
        inputs = _cargo_inputs(meta, crate) + [relpath(root + "/" + f) for f in config],
        batch = batch,
    )

# cargo names a crate that failed to build. Build errors stop other crates
# building too, unless cargo runs with --keep-going.
_CARGO_BUILD_FAILED = r"^error: could not compile `([^`]+)`"

# A nextest failure, crash or timeout names the test's binary, `crate` or
# `crate::name`. Exit code 100 means tests failed; on others, such as a build
# error, the crates not named may not have run.
_NEXTEST_FAILED = {
    "pattern": r"^\s+(?:FAIL|SIG[A-Z]+|TIMEOUT|ABORT|LEAK-FAIL) \[[^\]]*\] (?:\(\s*\d+/\d+\) )?([^:\s]+)|" + _CARGO_BUILD_FAILED,
    "exit": [100],
}

# cargo test exits 101 whether tests failed or the build did, and it has no
# --keep-going: after a build error, no tests ran.
_CARGO_TEST_FAILED = {
    "pattern": r"^error: (?:test|doctest) failed, to rerun pass `-p ([^`\s]+)|" + _CARGO_BUILD_FAILED,
    "stopped": _CARGO_BUILD_FAILED,
}

def cargo_test(ctx):
    """Run a crate's tests; cached while the crate and its local deps are unchanged.
    attrs: crate, runner ("cargo", or "nextest" for cargo-nextest, which skips doctests)."""
    runner = ctx.attrs.get("runner", "cargo")
    if runner == "nextest":
        after = ["--no-tests=pass", "--no-fail-fast"]
        return _cargo_batched(ctx, ["cargo", "nextest", "run"], after, [".config/nextest.toml"], _NEXTEST_FAILED)
    if runner != "cargo":
        fail("`runner` is \"cargo\" or \"nextest\", not \"{}\"".format(runner))
    return _cargo_batched(ctx, ["cargo", "test"], ["--no-fail-fast"], failed = _CARGO_TEST_FAILED)

def cargo_clippy(ctx):
    """Lint a crate with clippy, warnings as errors; cached like cargo_test. attrs: crate."""
    after = ["--all-targets", "--keep-going", "--", "-D", "warnings"]
    failed = {"pattern": _CARGO_BUILD_FAILED, "exit": [101]}
    return _cargo_batched(ctx, ["cargo", "clippy"], after, ["clippy.toml", ".clippy.toml"], failed)

# Builds the main packages it's given in one go, then moves each binary to
# bin/ in its package. go names a binary after its directory.
_GO_BUILD_BATCH = """d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
go build -o "$d/" "$@" || exit
for p; do mkdir -p "$p/bin" && mv "$d/${p##*/}" "$p/bin/"; done"""

def _go_list(ctx, args, **kwargs):
    """`go list -json` as a list: one package prints a single object, not a stream."""
    listed = ctx.run_json(["go", "list"] + args, **kwargs)
    return listed if type(listed) == "list" else [listed]

def _go_packages(ctx, pkg):
    """The packages `pkg` imports, then `pkg` itself, as `go list` prints them. For
    the package's own directory, one listing of its module serves every binary in it."""
    env = ["GOFLAGS", "GOWORK", "GOOS", "GOARCH", "CGO_ENABLED"]
    inputs = ["//**/*.go", "//**/go.mod", "//**/go.sum", "//**/go.work", "//**/go.work.sum"]
    gomod = ctx.run(["go", "env", "GOMOD"], inputs = ["//**/go.mod", "//**/go.work"], env = env).strip()
    if pkg == "." and gomod and inside(gomod):
        listed = _go_list(ctx, ["-e", "-json", "-deps", "./..."], dir = relpath(_parent(gomod)), inputs = inputs, env = env)
        here = "//" + ctx.package if ctx.package else ""
        for p in listed:
            if inside(p["Dir"]) and relpath(p["Dir"]) == here:
                index = {q["ImportPath"]: q for q in listed}
                return [index[d] for d in p.get("Deps") or [] if d in index] + [p]
    return _go_list(ctx, ["-json", "-deps", pkg], inputs = inputs, env = env)

def go_binary(ctx):
    """Build a Go main package. attrs: package (.), out (bin/<name>)."""
    pkg = ctx.attrs.get("package", ".")
    out = ctx.attrs.get("out", "bin/" + ctx.name)
    listed = _go_packages(ctx, pkg)
    inputs = ctx.glob(["//**/go.work", "//**/go.work.sum"])
    for p in listed:
        module = p.get("Module") or {}
        # Main modules, and modules replaced by a directory in the workspace.
        module = module.get("Replace") or module
        dir = module.get("Dir")
        if p.get("Standard") or not (dir and inside(dir)):
            continue
        for key in ["GoFiles", "CgoFiles", "CFiles", "HFiles", "SFiles", "EmbedFiles"]:
            inputs.extend([relpath(p["Dir"] + "/" + f) for f in p.get(key) or []])
        gomod = module.get("GoMod")
        if gomod and relpath(gomod) not in inputs:
            inputs.append(relpath(gomod))
            gosum = _parent(gomod) + "/go.sum"
            if ctx.exists(gosum):
                inputs.append(relpath(gosum))
    main = listed[-1]
    moddir = (main.get("Module") or {}).get("Dir", "")
    within = main["Dir"].removeprefix(moddir + "/")
    if pkg != "." or "out" in ctx.attrs or within == main["Dir"] or within.rsplit("/", 1)[-1] != ctx.name:
        return task(description = "go build " + pkg, run = [["go", "build", "-o", out, pkg]], inputs = inputs, outputs = [out])

    # Binaries of one module batch from its root, so shared packages compile once.
    return task(
        description = "go build " + pkg,
        run = [["go", "build", "-o", within + "/" + out, "./" + within]],
        dir = relpath(moddir),
        inputs = inputs,
        outputs = [out],
        batch = {"group": "go build", "run": ["sh", "-c", _GO_BUILD_BATCH, "sh"], "each": ["./" + within]},
    )

# Discoverers, run by `giant init`. Each gets a `ctx` for the workspace root
# and returns the tasks it found: {package path: {task name: entry}}, where an
# entry is a command string or a table, as in giant.toml.

def _add(found, pkg, name, entry):
    found.setdefault(pkg, {})[name] = entry

def discover_cargo(ctx):
    """Per crate: a cargo_binary task per binary, cargo_test and cargo_clippy."""
    found = {}
    seen = {}
    manifests = ctx.glob(["**/Cargo.toml"])
    if manifests and not ctx.which("cargo"):
        fail("cargo isn't on PATH, so crates weren't discovered")
    runner = {"runner": "nextest"} if ctx.which("cargo-nextest") else {}
    # Workspace roots first. A crate under one that isn't a member (a test
    # fixture, vendored code) is skipped: cargo refuses to read it.
    roots = [m for m in manifests if "[workspace]" in ctx.read(m)]
    others = [m for m in manifests if m not in roots]
    for manifest in roots + others:
        in_a_root = [r for r in roots if _parent(r) == "" or manifest.startswith(_parent(r) + "/")]
        if manifest in seen or (manifest in others and in_a_root):
            continue
        meta = ctx.run_json(
            ["cargo", "metadata", "--no-deps", "--format-version=1", "--manifest-path", manifest],
            inputs = ["**/Cargo.toml"],
        )
        for p in meta["packages"]:
            path = relpath(p["manifest_path"])
            seen[path] = True
            # cargo-fuzz targets need nightly and `cargo fuzz`, so plain builds fail.
            if (p.get("metadata") or {}).get("cargo-fuzz"):
                continue
            pkg, crate = _parent(path), p["name"]
            for t in p["targets"]:
                if "bin" not in t["kind"]:
                    continue
                entry = {"rule": "cargo_binary"}
                if t["name"] != crate:
                    entry.update(crate = crate, bin = t["name"])
                _add(found, pkg, t["name"], entry)
            _add(found, pkg, "test", dict({"rule": "cargo_test", "crate": crate}, **runner))
            _add(found, pkg, "lint", {"rule": "cargo_clippy", "crate": crate})
    # A virtual workspace: `giant test` at the root runs every crate's.
    if found and "" not in found:
        _add(found, "", "test", {"description": "Test every crate", "deps": ["//...:test"]})
        _add(found, "", "lint", {"description": "Clippy on every crate", "deps": ["//...:lint"]})
    return found

def _go_name(path):
    """The last element of an import path, skipping a major version (`/v2`)."""
    parts = path.split("/")
    last = parts[-1]
    if len(parts) > 1 and last.startswith("v") and last[1:].isdigit():
        return parts[-2]
    return last

def discover_go(ctx):
    """A go_binary task per main package and a test task per module."""
    found = {}
    mods = ctx.glob(["**/go.mod"])
    if mods and not ctx.which("go"):
        fail("go isn't on PATH, so Go modules weren't discovered")
    for mod in mods:
        dir = _parent(mod)
        listed = _go_list(ctx, ["-C", dir or ".", "-json", "./..."], inputs = ["**/*.go", "**/go.mod"])
        for p in listed:
            if p.get("Name") == "main":
                _add(found, relpath(p["Dir"]), _go_name(p["ImportPath"]), {"rule": "go_binary"})
        _add(found, dir, "test", {"description": "Run the Go tests", "run": [["go", "test", "./..."]]})
    return found

_NODE_LOCKS = [("pnpm-lock.yaml", "pnpm run"), ("yarn.lock", "yarn"), ("bun.lock", "bun run"), ("bun.lockb", "bun run"), ("package-lock.json", "npm run")]

# Scripts whose result only depends on the package's files, so they can be cached.
_NODE_CACHED = ["build", "test", "lint", "typecheck", "type-check", "check"]

# Directories a package's entry points name that a build writes.
_NODE_OUTPUTS = ["dist", "lib", "build", "out", "es", "esm", "cjs", "types"]

def _node_lock(ctx, dir):
    """The lock file nearest to workspace-relative `dir`, looking up to the root, and its runner."""
    for _ in range(len(dir.split("/")) + 1):
        for lock, tool in _NODE_LOCKS:
            path = dir + "/" + lock if dir else lock
            if ctx.exists("//" + path):
                return path, tool
        if not dir:
            break
        dir = _parent(dir)
    return None, "npm run"

def _node_outputs(manifest):
    """Build output directories, from the paths the manifest's entry points name."""
    todo = [manifest.get(k) for k in ["main", "module", "types", "typings", "bin", "exports", "files"]]
    paths = []
    for _ in range(1000):
        if not todo:
            break
        v = todo.pop()
        if type(v) == "string":
            paths.append(v)
        elif type(v) == "list":
            todo.extend(v)
        elif type(v) == "dict":
            todo.extend(v.values())
    dirs = {p.removeprefix("./").split("/")[0]: True for p in paths}
    return [d for d in _NODE_OUTPUTS if d in dirs]

def node_script(ctx):
    """Run a package.json script, cached on the package's files, the lock file and
    the local packages it depends on, after their builds. attrs: script (task name), outputs."""
    script = ctx.attrs.get("script", ctx.name)
    here = ctx.package
    packages = {}
    for path in _node_package_paths(ctx):
        manifest = ctx.read_json("//" + path)
        dir = _parent(path)
        packages[manifest.get("name") or dir] = (dir, manifest)
    lock, runner = _node_lock(ctx, here)
    inputs = ["**"] + (["//" + lock] if lock else [])
    deps = []
    queue = [ctx.read_json("package.json")]
    seen = {}
    for i in range(len(packages) + 1):
        if i == len(queue):
            break
        m = queue[i]
        for key in ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"]:
            for name in m.get(key) or {}:
                if name in packages and name not in seen:
                    seen[name] = True
                    dir, dep = packages[name]
                    inputs.append("//" + dir + "/**")
                    if "build" in (dep.get("scripts") or {}):
                        deps.append("//{}:build".format(dir))
                    queue.append(dep)
    cmd = runner + " " + script
    return task(
        description = cmd,
        run = cmd,
        inputs = inputs,
        outputs = ctx.attrs.get("outputs", []),
        deps = deps,
    )

def _node_workspace_globs(ctx, prefix, manifest):
    """The member globs of a workspace root: `workspaces` in package.json, or the
    `packages` list in pnpm-workspace.yaml. None when `prefix` (the directory with a
    trailing slash, or "") isn't a workspace root."""
    globs = manifest.get("workspaces")
    if type(globs) == "dict":
        globs = globs.get("packages")
    yaml = "//" + prefix + "pnpm-workspace.yaml"
    if not globs and ctx.exists(yaml):
        globs, listing = [], False
        for line in ctx.read(yaml).splitlines():
            if line.startswith("packages:"):
                listing = True
            elif listing and line.strip().startswith("- "):
                globs.append(line.strip()[2:].split(" #")[0].strip().strip("'\""))
            elif listing and line.strip() and not line.startswith((" ", "\t", "#")):
                break
    return globs or None

def _ws(ctx, path):
    """A path ctx.glob returned, made workspace-relative."""
    if path.startswith("//"):
        return path.removeprefix("//")
    return ctx.package + "/" + path if ctx.package else path

def _node_package_paths(ctx):
    """Workspace-relative paths of the package.json files that are workspace roots,
    workspace members, or not under a workspace root. Others, like templates and
    fixtures, aren't packages."""
    paths = [_ws(ctx, p) for p in ctx.glob(["//**/package.json"], exclude = ["//**/node_modules/**"])]
    members = {}
    for path in paths:
        prefix = path.removesuffix("package.json")
        globs = _node_workspace_globs(ctx, prefix, ctx.read_json("//" + path))
        if globs != None:
            include = ["//" + prefix + g.removesuffix("/") + "/package.json" for g in globs if not g.startswith("!")]
            exclude = ["//" + prefix + g[1:] for g in globs if g.startswith("!")] + ["//**/node_modules/**"]
            members[_parent(path)] = {_parent(_ws(ctx, m)): True for m in ctx.glob(include, exclude = exclude)}
    # Outside in, so a member of a workspace that isn't kept isn't either.
    kept = {}
    for path in sorted(paths, key = lambda p: p.count("/")):
        dir = _parent(path)
        above = [r for r in members if r != dir and (r == "" or dir.startswith(r + "/"))]
        nearest = max(above, key = len) if above else None
        kept[dir] = nearest == None or (kept[nearest] and dir in members[nearest])
    return [p for p in paths if kept[_parent(p)]]

def discover_node(ctx):
    """A task per package.json script, run with the package manager whose lock file is
    nearest. Builds that name their outputs, tests, lints and type checks are cached."""
    found = {}
    for path in _node_package_paths(ctx):
        dir = _parent(path)
        manifest = ctx.read_json(path)
        runner = _node_lock(ctx, dir)[1]
        for script in manifest.get("scripts") or {}:
            name = script.replace(":", "-")
            if " " in name or "/" in name or "#" in name:
                continue
            outputs = []
            if script == "build":
                # A directory holding files git doesn't ignore is source, not output.
                kept = ctx.glob([_under(dir)])
                prefix = dir + "/" if dir else ""
                outputs = [d for d in _node_outputs(manifest) if not [f for f in kept if f.startswith(prefix + d + "/")]]
            if script in _NODE_CACHED and (script != "build" or outputs):
                entry = {"rule": "node_script"}
                if outputs:
                    entry["outputs"] = outputs
                _add(found, dir, name, entry)
            else:
                _add(found, dir, name, runner + " " + script)
    return found

def _copy_sources(dockerfile):
    """Source paths of COPY and ADD lines, leaving out copies between stages."""
    sources = []
    for line in dockerfile.splitlines():
        words = line.replace("[", " ").replace("]", " ").replace(",", " ").replace('"', " ").split()
        if len(words) < 3 or words[0].upper() not in ("COPY", "ADD"):
            continue
        if [w for w in words if w.startswith("--from")]:
            continue
        sources.extend([w for w in words[1:-1] if not w.startswith("--")])
    return sources

def _topmost_projects(ctx, file):
    """For build files like CMakeLists.txt: each topmost one that calls project(),
    by directory, with the lowercased text of every build file inside it.
    Projects inside another one are part of it, or examples, fixtures and
    subprojects, so they're left out."""
    dirs = {_parent(path): ctx.read(path).lower() for path in ctx.glob(["**/" + file])}
    projects = {}
    for dir, text in dirs.items():
        above = [d for d in dirs if d != dir and (d == "" or dir.startswith(d + "/"))]
        if not above and "project(" in text:
            projects[dir] = [t for d, t in dirs.items() if not dir or d == dir or d.startswith(dir + "/")]
    return projects

def discover_cmake(ctx):
    """Per topmost CMake project: `build`, configuring and building in build/,
    and `test` with ctest when it enables tests."""
    found = {}
    for dir, texts in _topmost_projects(ctx, "CMakeLists.txt").items():
        _add(found, dir, "build", {
            "description": "Configure and build in build/",
            "run": "cmake -S . -B build && cmake --build build",
        })
        if [t for t in texts if "enable_testing(" in t or "include(ctest)" in t]:
            _add(found, dir, "test", {
                "description": "Run the tests with ctest",
                # ctest reads the jobserver, so -j only sets its upper limit.
                "run": "ctest --test-dir build --output-on-failure -j \"$GIANT_JOBS\"",
                "deps": ["build"],
            })
    return found

# With giant's sccache server running, sccache goes in front of every compiler
# given in the environment. Meson only adds it itself when it picks the
# compiler, and Nix's Meson reads CC_FOR_BUILD before CC.
_MESON_BUILD = """if [ -n "${SCCACHE_SERVER_PORT:-}" ]; then
  for v in CC CXX CC_FOR_BUILD CXX_FOR_BUILD; do
    eval "c=\\${$v:-}"
    [ -z "$c" ] || export "$v=sccache $c"
  done
fi
meson setup build && meson compile -C build"""

def meson_build(ctx):
    """Set up a Meson project in build/ and compile it, with giant's sccache
    server when it runs."""
    return task(description = "Set up and compile in build/", run = _MESON_BUILD)

def discover_meson(ctx):
    """Per topmost Meson project: `build`, set up and compiled in build/, and
    `test` with `meson test` when it declares tests."""
    found = {}
    for dir, texts in _topmost_projects(ctx, "meson.build").items():
        _add(found, dir, "build", {"rule": "meson_build"})
        if [l for t in texts for l in t.splitlines() if l.strip().startswith("test(")]:
            _add(found, dir, "test", {
                "description": "Run the tests with meson test",
                "run": "meson test -C build --no-rebuild --print-errorlogs --num-processes \"$GIANT_JOBS\"",
                "deps": ["build"],
                # meson test ignores the jobserver: it runs alone, with every slot.
                "cpus": "all",
            })
    return found

def discover_docker(ctx):
    """A `docker build` task per Dockerfile. A COPY of a file named like a
    binary that the cargo or go discoverer finds makes the image depend on it."""
    bins = {}
    # Without cargo or go their binaries are unknown, and images just don't depend on them.
    for tool, discover in [("cargo", discover_cargo), ("go", discover_go)]:
        found = discover(ctx) if ctx.which(tool) else {}
        for pkg, tasks in found.items():
            for name, entry in tasks.items():
                if entry.get("rule") in ("cargo_binary", "go_binary"):
                    bins[name] = "//{}:{}".format(pkg, name)
    found = {}
    for path in ctx.glob(["**/Dockerfile", "**/Dockerfile.*", "**/*.Dockerfile"], exclude = ["**/*.dockerignore"]):
        pkg, file = _parent(path), path.rsplit("/", 1)[-1]
        variant = file.removeprefix("Dockerfile").removeprefix(".").removesuffix(".Dockerfile")
        base = pkg.rsplit("/", 1)[-1] or "app"
        image = (base + "-" + variant if variant and variant != base else base).lower()
        copied = [s.rsplit("/", 1)[-1] for s in _copy_sources(ctx.read(path))]
        deps = sorted({bins[name]: None for name in copied if name in bins})
        entry = {"description": "Build the {} image".format(image), "run": [["docker", "build", "-f", file, "-t", image, "."]]}
        if deps:
            entry["deps"] = deps
        _add(found, pkg, "image-" + variant if variant else "image", entry)
    return found

def discover_nix(ctx):
    """A `nix build` task per flake package for this system, named nix-<package>.
    Not cached by giant: nix has a store and cache of its own."""
    found = {}
    flakes = ctx.glob(["**/flake.nix"])
    if not flakes or not ctx.which("nix"):
        return found
    system = ctx.run(["nix", "eval", "--impure", "--raw", "--expr", "builtins.currentSystem"]).strip()
    for flake in flakes:
        dir = _parent(flake)
        shown = ctx.run_json(
            ["nix", "flake", "show", "--json", "./" + dir],
            inputs = ["**/flake.nix", "**/flake.lock"],
        )
        for name in (shown.get("packages") or {}).get(system) or {}:
            if ":" in name or "/" in name or " " in name:
                continue  # not a valid task name
            _add(found, dir, "nix-" + name, {"description": "nix build .#" + name, "run": [["nix", "build", ".#" + name]]})
    return found
