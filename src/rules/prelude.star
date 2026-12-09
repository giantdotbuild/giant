# Built-in rules. Each takes a `ctx` and returns `task(...)`.
#
# ctx.name, ctx.package, ctx.attrs (the task's extra fields from giant.toml)
# ctx.read(path), ctx.exists(path), ctx.glob(include, exclude = [])
# ctx.env(name, default = ""), ctx.run(cmd, inputs = [], env = [], dir = ""), ctx.run_json(...)
# relpath(path): an absolute path as a package-relative (or //) path
# inside(path): whether an absolute path is inside the workspace

# Files cargo reads besides the crates' own, so changing them invalidates results.
_CARGO_CONFIG = ["Cargo.toml", ".cargo/config.toml", ".cargo/config", "rust-toolchain.toml", "rust-toolchain"]
# What cargo, rustc and the C compilers build scripts start read from the environment, and change
# what's built. `NAME*` is every variable starting with NAME. Launchers like sccache are left
# out: they don't change the result, and a machine with one shares results with one without.
_CARGO_ENV = ["RUSTFLAGS", "RUSTDOCFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_ENCODED_RUSTDOCFLAGS",
    "CARGO_BUILD_*", "CARGO_PROFILE_*", "CARGO_TARGET_*", "CC", "CC_*", "CXX", "CXX_*", "CFLAGS*",
    "CXXFLAGS*", "AR", "AR_*", "PKG_CONFIG*"]
# The programs a cargo command runs, past cargo and rustc, by subcommand.
_CARGO_TOOLS = {
    "nextest": ["cargo-nextest"],
    "clippy": ["clippy-driver -vV"],
    "zigbuild": ["cargo-zigbuild", "zig version"],
}
_ZIGBUILD_OWN_CACHE = 'd=$(mktemp -d) && trap "rm -rf \"$d\"" EXIT && CARGO_ZIGBUILD_CACHE_DIR=$d "$@"'

def _cargo_metadata(ctx):
    return ctx.run_json(
        ["cargo", "metadata", "--format-version=1"],
        inputs = ["//**/Cargo.toml", "//**/Cargo.lock", "//**/.cargo/config.toml", "//**/.cargo/config"],
        env = ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_HOME"],
        dir = "//" + _cargo_workspace_dir(ctx),
    )

def _cargo_workspace_dir(ctx):
    """The nearest directory up from the package whose Cargo.toml has `[workspace]`, so every
    crate of a workspace shares one `cargo metadata`; the package when there is none."""
    dir = ctx.package
    for _ in range(len(dir.split("/")) + 1):
        manifest = "//" + dir + "/Cargo.toml" if dir else "//Cargo.toml"
        if ctx.exists(manifest) and "\n[workspace]" in "\n" + ctx.read(manifest):
            return dir
        if not dir:
            break
        dir = _parent(dir)
    return ctx.package

def _parent(path):
    return path.rsplit("/", 1)[0] if "/" in path else ""

def _under(dir):
    return dir + "/**" if dir else "**"

def _cargo_closure(meta, crate):
    """`crate` and every local crate it depends on, as packages from `meta`."""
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
    return [by_id[id] for id in sorted(seen.keys())]

def _cargo_inputs(meta, crate):
    inputs = []
    for p in _cargo_closure(meta, crate):
        dir = relpath(_parent(p["manifest_path"]))
        inputs.append(_under(dir))
        # What a crate reads besides its own files, from `[package.metadata.giant]`: `data`,
        # files outside its directory, like an `include_str!` of a shared file, relative to the
        # crate or `//` for the root; `env`, variables it bakes in with `env!` or `option_env!`.
        giant = (p.get("metadata") or {}).get("giant") or {}
        inputs.extend([d if d.startswith("//") else (dir + "/" if dir else "") + d for d in giant.get("data", [])])
        inputs.extend(["$" + v for v in giant.get("env", [])])
    root = meta["workspace_root"]
    inputs.extend([relpath(root + "/" + f) for f in ["Cargo.lock"] + _CARGO_CONFIG])
    inputs.extend(["$" + v for v in _CARGO_ENV])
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
    """Build a binary with cargo; binaries that miss the cache together build in one cargo command.
    attrs: crate, bin, profile (release), target (the host's), subcommand (build), as in `cargo zigbuild`."""
    crate = ctx.attrs.get("crate", ctx.name)
    bin = ctx.attrs.get("bin", crate)
    flags, dir = _profile(ctx)
    target = ctx.attrs.get("target")
    meta = _cargo_metadata(ctx)
    if not [t for p in meta["packages"] if p["name"] == crate for t in p["targets"] if t["name"] == bin and "bin" in t["kind"]]:
        fail("crate `{}` has no binary `{}`".format(crate, bin))
    target_dir = meta["target_directory"]
    if not inside(target_dir):
        fail("cargo's target directory {} is outside the workspace, so giant can't cache its binaries; use a `run` task instead".format(target_dir))
    if target:
        dir = target + "/" + dir
        # Every build locks its target dir's host profile, which a cross build uses for build scripts
        # and proc macros: in a directory of its own, it doesn't wait on builds for other targets.
        target_dir += "/build-" + target
        flags = flags + ["--target", target, "--target-dir", target_dir.removeprefix(meta["workspace_root"] + "/")]
    out = target_dir + "/" + dir + "/" + bin
    cmd = ["cargo", ctx.attrs.get("subcommand", "build")] + flags
    # cargo-zigbuild races on its cache dir when builds run side by side: give each command its own.
    wrap = ["sh", "-c", _ZIGBUILD_OWN_CACHE, "sh"] if cmd[1] == "zigbuild" else []
    return _cargo_batched(
        ctx,
        cmd,
        ["--keep-going"],
        failed = _CARGO_KEEP_GOING_FAILED,
        meta = meta,
        each = ["--bin", bin],
        wrap = wrap,
        description = "{} {} ({})".format(" ".join(cmd[:2]), bin, dir),
        outputs = [relpath(out)],
        depfile = relpath(out + ".d"),
    )

def _cargo_batched(ctx, cmd, after = [], config = [], failed = None, meta = None, each = [], wrap = [], **fields):
    """`cmd -p crate each after`, run from the cargo workspace root, so the crates that
    miss the cache together share one cargo command. config: files at that root it
    reads. failed: how the output names a failing crate, as `batch.failed`. wrap: a
    command the whole line runs under. fields: more `task()` fields."""
    crate = ctx.attrs.get("crate", ctx.name)
    meta = meta or _cargo_metadata(ctx)
    root = meta["workspace_root"]
    each = ["-p", crate] + each
    batch = {"group": " ".join(cmd), "run": wrap + cmd, "each": each, "after": after}
    if failed:
        batch.update(id = crate, failed = failed)
    fields.setdefault("description", " ".join(cmd + each))
    return task(
        run = [wrap + cmd + each + after],
        tools = ["cargo", "rustc -vV"] + _CARGO_TOOLS.get(cmd[1], []),
        dir = relpath(root),
        inputs = _cargo_inputs(meta, crate) + [relpath(root + "/" + f) for f in config],
        batch = batch,
        **fields
    )

# cargo names a crate that failed to build. Build errors stop other crates
# building too, unless cargo runs with --keep-going.
_CARGO_BUILD_FAILED = r"^error: could not compile `([^`]+)`"
_CARGO_KEEP_GOING_FAILED = {"pattern": _CARGO_BUILD_FAILED, "exit": [101]}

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
    return _cargo_batched(ctx, ["cargo", "clippy"], after, ["clippy.toml", ".clippy.toml"], _CARGO_KEEP_GOING_FAILED)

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
        return task(description = "go build " + pkg, run = [["go", "build", "-o", out, pkg]], inputs = inputs, outputs = [out], tools = ["go version"])

    # Binaries of one module batch from its root, so shared packages compile once.
    return task(
        description = "go build " + pkg,
        run = [["go", "build", "-o", within + "/" + out, "./" + within]],
        dir = relpath(moddir),
        inputs = inputs,
        tools = ["go version"],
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

def _nearest_lock(ctx, dir, locks, default):
    """The lock file nearest to workspace-relative `dir`, looking up to the root, and its
    runner: the first of `locks`, (file, runner) pairs, found. (None, default) without one."""
    for _ in range(len(dir.split("/")) + 1):
        for lock, tool in locks:
            path = dir + "/" + lock if dir else lock
            if ctx.exists("//" + path):
                return path, tool
        if not dir:
            break
        dir = _parent(dir)
    return None, default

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
    """Run a package.json script, cached on the package's files, the lock file, shared
    config in the directories above it and the local packages it depends on, after their builds. attrs: script (task name), outputs."""
    script = ctx.attrs.get("script", ctx.name)
    here = ctx.package
    packages = {}
    for path in _node_package_paths(ctx):
        manifest = ctx.read_json("//" + path)
        dir = _parent(path)
        packages[manifest.get("name") or dir] = (dir, manifest)
    lock, runner = _nearest_lock(ctx, here, _NODE_LOCKS, "npm run")
    inputs = ["**"] + (["//" + lock] if lock else []) + _node_shared_config(here)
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
        tools = [runner.split(" ")[0], "node"],
        inputs = inputs,
        outputs = ctx.attrs.get("outputs", []),
        deps = deps,
    )

# Config members pick up from the directories above them: tsconfig `extends`, and the
# root configs eslint, prettier, babel and browserslist look for.
_NODE_SHARED_CONFIG = [
    "package.json", "tsconfig*.json", ".npmrc", ".browserslistrc", ".eslintrc*", "eslint.config.*",
    ".prettierrc*", "prettier.config.*", ".babelrc*", "babel.config.*", "biome.json*",
]

def _node_shared_config(dir):
    """Patterns for `_NODE_SHARED_CONFIG` in each directory above workspace-relative `dir`."""
    parts = dir.split("/") if dir else []
    return [
        "//" + "/".join(parts[:i] + [p])
        for i in reversed(range(len(parts)))
        for p in _NODE_SHARED_CONFIG
    ]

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
        runner = _nearest_lock(ctx, dir, _NODE_LOCKS, "npm run")[1]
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

_PY_LOCKS = [("uv.lock", "uv run"), ("poetry.lock", "poetry run"), ("pdm.lock", "pdm run")]

# What Python and its tools write next to the code, for repos that don't ignore it.
_PY_SCRATCH = ["!//**/" + d + "/**" for d in ["__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".venv", "venv"]]

# Config files whose presence says a project uses a tool.
_PY_CONFIGS = ["pytest.ini", "conftest.py", "ruff.toml", ".ruff.toml", "mypy.ini", ".mypy.ini", "pyrightconfig.json"]

def _py_name(spec):
    """The normalized project name in a dependency spec like `Core[cli]>=1`."""
    for c in "[<>=!~;( @".elems():
        spec = spec.split(c)[0]
    return spec.strip().lower().replace("_", "-").replace(".", "-")

def _py_deps(toml):
    """Normalized names of everything a pyproject.toml depends on, dev groups included."""
    project = toml.get("project", {})
    specs = list(project.get("dependencies", []))
    for group in list(project.get("optional-dependencies", {}).values()) + list(toml.get("dependency-groups", {}).values()):
        specs += [s for s in group if type(s) == "string"]
    poetry = toml.get("tool", {}).get("poetry", {})
    specs += poetry.get("dependencies", {}).keys()
    for group in poetry.get("group", {}).values():
        specs += group.get("dependencies", {}).keys()
    return [_py_name(s) for s in specs]

def _py_projects(ctx):
    """Python projects as (dir, parsed pyproject.toml, workspace member): each topmost
    one, and the members of uv workspaces. Others inside a project are fixtures or
    examples, so they're left out."""
    found = {}
    for path in [_ws(ctx, p) for p in ctx.glob(["//**/pyproject.toml"])]:
        toml = ctx.read_toml("//" + path)
        tool = toml.get("tool", {})
        if "project" in toml or "poetry" in tool or "workspace" in tool.get("uv", {}):
            found[_parent(path)] = toml
    top = [d for d in found if not [p for p in found if p != d and (p == "" or d.startswith(p + "/"))]]
    projects = [(d, found[d], False) for d in top]
    for dir in top:
        ws = found[dir].get("tool", {}).get("uv", {}).get("workspace", {})
        prefix = dir + "/" if dir else ""
        members = [_parent(_ws(ctx, m)) for m in ctx.glob(
            ["//" + prefix + m + "/pyproject.toml" for m in ws.get("members", [])],
            exclude = ["//" + prefix + e + "/pyproject.toml" for e in ws.get("exclude", [])],
        )]
        projects += [(m, found[m], True) for m in members if m in found and m not in top]
    return projects

def python_tool(ctx):
    """Run a Python tool (attrs: tool) with the project's package manager, cached on the
    project's files, its lock file and the workspace projects it depends on."""
    projects = {d: t for d, t, _ in _py_projects(ctx)}
    by_name = {}
    for d, t in projects.items():
        by_name[_py_name(t.get("project", {}).get("name") or t.get("tool", {}).get("poetry", {}).get("name") or "")] = d
    lock, runner = _nearest_lock(ctx, ctx.package, _PY_LOCKS, "")
    inputs = ["**"]
    # A tool neither the project nor its workspace root depends on, like ruff from
    # pre-commit, runs from the PATH.
    deps = _py_deps(projects.get(ctx.package, {}))
    if lock:
        root = _parent(lock)
        # The lock, and the workspace root's settings the tools read.
        inputs += ["//" + lock, "//" + (root + "/" if root else "") + "pyproject.toml"]
        deps += _py_deps(projects.get(root, {}))
    queue = [ctx.package]
    for i in range(len(projects) + 1):
        if i == len(queue):
            break
        for name in _py_deps(projects.get(queue[i], {})):
            dir = by_name.get(name)
            if dir != None and dir not in queue:
                queue.append(dir)
                inputs.append("//" + _under(dir))
    tool = ctx.attrs.get("tool", ctx.name)
    cmd = (runner + " " if runner and _py_name(tool.split(" ")[0]) in deps else "") + tool
    return task(description = cmd, run = cmd, inputs = inputs + _PY_SCRATCH, tools = [cmd.split(" ")[0]])

def discover_python(ctx):
    """For each Python project: `test` with pytest, `lint` with ruff and `typecheck` with
    pyright or mypy, when it uses them. A uv workspace's members get only their own
    tests, as the workspace's lint and type check cover them."""
    found = {}
    for dir, toml, member in _py_projects(ctx):
        prefix = dir + "/" if dir else ""
        files = [prefix + "pyproject.toml"] + ctx.glob([prefix + "requirements*.txt"])
        text = " ".join([ctx.read("//" + f) for f in files] + [c for c in _PY_CONFIGS if ctx.exists("//" + prefix + c)]).lower()
        tool = toml.get("tool", {})
        tests = ctx.glob([prefix + "**/test_*.py", prefix + "**/*_test.py"])
        if "pytest" in text and tests:
            _add(found, dir, "test", {"rule": "python_tool", "tool": "pytest"})
        if member:
            continue
        if "ruff" in text:
            _add(found, dir, "lint", {"rule": "python_tool", "tool": "ruff check"})
        if "pyright" in tool or "basedpyright" in tool or "pyrightconfig.json" in text:
            _add(found, dir, "typecheck", {"rule": "python_tool", "tool": "pyright"})
        elif "mypy" in tool or "mypy.ini" in text:
            # Without `files` in its settings, mypy needs to be told what to check.
            _add(found, dir, "typecheck", {"rule": "python_tool", "tool": "mypy" if "files" in tool.get("mypy", {}) else "mypy ."})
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

# With giant's remote over HTTP (`compilers = true`), an init script points Gradle's
# build cache at the server's /gradle/ endpoint, whatever the build's settings say.
_GRADLE_CACHE = """set --
case ${GIANT_REMOTE_CACHE:-} in http://*|https://*)
  init="$GIANT_ROOT/.giant/gradle-cache.gradle"
  mkdir -p "$GIANT_ROOT/.giant"
  cat > "$init" <<'GRADLE'
gradle.settingsEvaluated { settings ->
  settings.buildCache.remote(HttpBuildCache) {
    url = System.getenv('GIANT_REMOTE_CACHE').replaceAll('/+$', '') + '/gradle/'
    push = System.getenv('GIANT_CACHE_UPLOAD') != '0'
    allowInsecureProtocol = true
    def token = System.getenv('GIANT_CACHE_TOKEN')
    if (token) { credentials { username = 'giant'; password = token } }
  }
}
GRADLE
  set -- --init-script "$init" --build-cache;;
esac
"""

def gradle_task(ctx):
    """Run Gradle tasks (attrs: tasks, default the task name) with the wrapper if the
    build has one, using giant's -j as Gradle's worker count. Not cached: Gradle
    keeps track of what's up to date itself."""
    gradle = "./gradlew" if ctx.exists("gradlew") else "gradle"
    tasks = ctx.attrs.get("tasks", ctx.name)
    return task(
        description = "{} {}".format(gradle, tasks),
        run = _GRADLE_CACHE + '{} "$@" --max-workers="$GIANT_JOBS" {}'.format(gradle, tasks),
    )

def discover_gradle(ctx):
    """For each topmost Gradle build, `build` (assemble) and `test`. Builds inside
    another one, like its subprojects and buildSrc, are part of it."""
    files = ctx.glob(["**/settings.gradle", "**/settings.gradle.kts", "**/build.gradle", "**/build.gradle.kts"])
    dirs = {_parent(f): True for f in files}
    found = {}
    for dir in dirs:
        if not any([d != dir and (d == "" or dir.startswith(d + "/")) for d in dirs]):
            _add(found, dir, "build", {"rule": "gradle_task", "tasks": "assemble"})
            _add(found, dir, "test", {"rule": "gradle_task"})
    return found

# Picks the first image builder on the PATH when the task runs, so the command, and
# with it the key and the pushed tag, is the same on every machine.
_CONTAINER_PICK = """t=
for c in docker podman buildah; do
  if command -v "$c" >/dev/null; then t=$c; break; fi
done
[ -n "$t" ] || { echo "no docker, podman or buildah on the PATH" >&2; exit 127; }
"""

def _dockerignore(ctx):
    """The package's .dockerignore patterns as input excludes. A `!` line brings
    files back, which excludes can't, so with one nothing is left out."""
    if not ctx.exists(".dockerignore"):
        return []
    lines = [l.strip().strip("/") for l in ctx.read(".dockerignore").splitlines()]
    patterns = [l for l in lines if l and not l.startswith("#")]
    if any([p.startswith("!") for p in patterns]):
        return []
    return ["!" + p for p in patterns]

def container_image(ctx):
    """Build a container image (attrs: image, dockerfile, tool, push) with `tool`, like
    "podman" or "docker buildx", or else the first of docker, podman and buildah on
    the PATH. With `push`, a repository like "reg.example.com/api", the image is
    cached on its build context: tagged with the task's key, pushed, and found in
    the registry by skopeo, or `docker manifest inspect` without it."""
    image = ctx.attrs.get("image", ctx.name)
    pick = "t='{}'\n".format(ctx.attrs["tool"]) if ctx.attrs.get("tool") else _CONTAINER_PICK
    build = '$t build -f {} -t {}'.format(ctx.attrs.get("dockerfile", "Dockerfile"), image)
    push = ctx.attrs.get("push")
    if not push:
        return task(description = "Build the {} image".format(image), run = pick + build + " .")
    ref = push + ":$GIANT_KEY"
    return task(
        description = "Build the {} image and push it to {}".format(image, push),
        run = pick + "{} -t {} . && ${{t%% *}} push {}".format(build, ref, ref),
        inputs = ["**"] + _dockerignore(ctx),
        exists = "if command -v skopeo >/dev/null; then skopeo inspect --raw docker://{0}; else docker manifest inspect {0}; fi".format(ref),
    )

def discover_docker(ctx):
    """A `container_image` task per Dockerfile. A COPY of a file named like a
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
        entry = {"rule": "container_image", "image": image}
        if file != "Dockerfile":
            entry["dockerfile"] = file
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
