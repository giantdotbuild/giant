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
        return ("--release", "release")
    if profile in ("dev", "debug"):
        return ("", "debug")
    return ("--profile " + profile, profile)

def cargo_binary(ctx):
    """Build a binary with cargo. attrs: crate, bin, profile (release)."""
    crate = ctx.attrs.get("crate", ctx.name)
    bin = ctx.attrs.get("bin", crate)
    flag, dir = _profile(ctx)
    meta = _cargo_metadata(ctx)
    out = meta["target_directory"] + "/" + dir + "/" + bin
    return task(
        description = "cargo build {} ({})".format(bin, dir),
        run = " ".join([p for p in ["cargo build", flag, "-p", crate, "--bin", bin] if p]),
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
        run = "cargo test -p " + crate,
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
        run = "go build -o {} {}".format(out, pkg),
        inputs = inputs,
        outputs = [out],
    )
