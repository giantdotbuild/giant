# Built-in rules. Each takes a `ctx` and returns `task(...)`.
#
# ctx.name, ctx.package, ctx.attrs (the task's extra fields from giant.toml)
# ctx.read(path), ctx.exists(path), ctx.glob(include, exclude = [])
# ctx.env(name, default = ""), ctx.run(cmd, inputs = []), ctx.run_json(cmd, inputs = [])
# relpath(path): an absolute path as a package-relative (or //) path

def _cargo_metadata(ctx):
    return ctx.run_json(
        ["cargo", "metadata", "--format-version=1"],
        inputs = ["//**/Cargo.toml", "//**/Cargo.lock"],
    )

def _dirname(path):
    return path.rsplit("/", 1)[0]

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
    return [_dirname(by_id[id]["manifest_path"]) for id in sorted(seen.keys())]

def _cargo_inputs(meta, crate):
    inputs = [_under(relpath(d)) for d in _cargo_closure(meta, crate)]
    lock = meta["workspace_root"] + "/Cargo.lock"
    inputs.append(relpath(lock))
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
    out = meta["target_directory"] + "/" + dir + "/" + bin
    return task(
        description = "cargo build {} ({})".format(bin, dir),
        run = [["cargo", "build"] + flags + ["-p", crate, "--bin", bin]],
        inputs = _cargo_inputs(meta, crate),
        outputs = [relpath(out)],
        depfile = relpath(out + ".d"),
    )

def cargo_test(ctx):
    """Run a crate's tests; cached while the crate and its local deps are unchanged. attrs: crate."""
    crate = ctx.attrs.get("crate", ctx.name)
    meta = _cargo_metadata(ctx)
    return task(
        description = "cargo test -p " + crate,
        run = [["cargo", "test", "-p", crate]],
        inputs = _cargo_inputs(meta, crate),
    )

def go_binary(ctx):
    """Build a Go main package. attrs: package (.), out (bin/<name>)."""
    pkg = ctx.attrs.get("package", ".")
    out = ctx.attrs.get("out", "bin/" + ctx.name)
    listed = ctx.run_json(
        ["go", "list", "-json", "-deps", pkg],
        inputs = ["//**/*.go", "//**/go.mod", "//**/go.sum"],
    )
    inputs = []
    for p in listed:
        module = p.get("Module") or {}
        if p.get("Standard") or not module.get("Main"):
            continue
        for key in ["GoFiles", "CgoFiles", "CFiles", "HFiles", "SFiles", "EmbedFiles"]:
            inputs.extend([relpath(p["Dir"] + "/" + f) for f in p.get(key) or []])
        gomod = module.get("GoMod")
        if gomod and relpath(gomod) not in inputs:
            inputs.append(relpath(gomod))
            gosum = _dirname(gomod) + "/go.sum"
            if ctx.exists(gosum):
                inputs.append(relpath(gosum))
    return task(
        description = "go build " + pkg,
        run = [["go", "build", "-o", out, pkg]],
        inputs = inputs,
        outputs = [out],
    )

# Discoverers, run by `giant init`. Each gets a `ctx` for the workspace root
# and returns the tasks it found: {package path: {task name: entry}}, where an
# entry is a command string or a table, as in giant.toml.

def _parent(path):
    return path.rsplit("/", 1)[0] if "/" in path else ""

def _add(found, pkg, name, entry):
    found.setdefault(pkg, {})[name] = entry

def discover_cargo(ctx):
    """A cargo_binary task per binary and a cargo_test task per crate."""
    found = {}
    seen = {}
    for manifest in ctx.glob(["**/Cargo.toml"]):
        if manifest in seen:
            continue
        meta = ctx.run_json(
            ["cargo", "metadata", "--no-deps", "--format-version=1", "--manifest-path", manifest],
            inputs = ["**/Cargo.toml"],
        )
        for p in meta["packages"]:
            path = relpath(p["manifest_path"])
            seen[path] = True
            pkg, crate = _parent(path), p["name"]
            for t in p["targets"]:
                if "bin" not in t["kind"]:
                    continue
                entry = {"rule": "cargo_binary"}
                if t["name"] != crate:
                    entry.update(crate = crate, bin = t["name"])
                _add(found, pkg, t["name"], entry)
            _add(found, pkg, "test", {"rule": "cargo_test", "crate": crate})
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
    for mod in ctx.glob(["**/go.mod"]):
        dir = _parent(mod)
        listed = ctx.run_json(
            ["go", "list", "-C", dir or ".", "-json", "./..."],
            inputs = ["**/*.go", "**/go.mod"],
        )
        for p in listed:
            if p.get("Name") == "main":
                _add(found, relpath(p["Dir"]), _go_name(p["ImportPath"]), {"rule": "go_binary"})
        _add(found, dir, "test", {"description": "Run the Go tests", "run": [["go", "test", "./..."]]})
    return found

def discover_node(ctx):
    """A task per package.json script, run with the package manager in use."""
    runner = "npm run"
    for lock, tool in [("pnpm-lock.yaml", "pnpm run"), ("yarn.lock", "yarn"), ("bun.lock", "bun run"), ("bun.lockb", "bun run")]:
        if ctx.exists(lock):
            runner = tool
            break
    found = {}
    for path in ctx.glob(["**/package.json"], exclude = ["**/node_modules/**"]):
        scripts = json.decode(ctx.read(path)).get("scripts") or {}
        for script in scripts:
            name = script.replace(":", "-")
            if not (" " in name or "/" in name or "#" in name):
                _add(found, _parent(path), name, runner + " " + script)
    return found
