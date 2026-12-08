+++
title = "Writing a rule"
description = "A rule is a Starlark function that gets a ctx and returns tasks. A discoverer is one that returns tasks for giant init to write."
weight = 10
+++

## A first rule

Say you build a site with Zola and want it cached on its content and theme:

```python,name=rules/site.star
def site(ctx):
    pages = ctx.glob(["content/**/*.md"])
    theme = ctx.attrs.get("theme", "default")
    return task(
        description = "Build the site with the {} theme".format(theme),
        run = [["zola", "build", "--output-dir", "public"]],
        inputs = pages + ["config.toml", "themes/" + theme + "/"],
        outputs = ["public/"],
    )
```

```toml,name=giant.toml
[task.site]
rule = "//rules/site.star:site"
theme = "even"
```

A rule reference is `path/to/file.star:function`, relative to the package, or to the root with
`//`. `theme` isn't a task field, so it ends up in `ctx.attrs`. `task(...)` takes the same fields
as a task in `giant.toml`.

Prefer argument lists for `run` in rules. They run without a shell, so file names with spaces
can't break anything.

## Asking a tool

Most useful rules ask something about the project. `ctx.run` and `ctx.run_json` run a command and
cache the result on the command and the files you list in `inputs`:

```python,name=rules/go.star
def go_test(ctx):
    pkg = ctx.run_json(["go", "list", "-json", "."], inputs = ["*.go", "//go.mod"])
    files = (pkg.get("GoFiles") or []) + (pkg.get("TestGoFiles") or [])
    return task(
        description = "go test " + pkg["ImportPath"],
        run = [["go", "test", "."]],
        inputs = files + ["//go.mod"],
    )
```

Declare what the command reads. Its result is cached on the command and those files, so a
change to anything left out won't make it run again. That's what keeps `cargo metadata` from
running on every invocation in the built-in rules.

## Several tasks

A rule can return a list, so each piece is cached on its own. Give the extra ones a `name`:

```python,name=tools/images.star
def images(ctx):
    tasks = []
    for src in ctx.glob(["img/*.png"]):
        name = src.removeprefix("img/").removesuffix(".png")
        out = "out/{}.png".format(name)
        tasks.append(task(
            name = name,
            run = [["pngquant", src, "-o", out]],
            inputs = [src],
            outputs = [out],
        ))
    return tasks
```

With `rule = "//tools/images.star:images"` on a task called `assets`, `giant assets` runs them
all, a changed image reruns only its own task, and `giant assets#logo` runs one. In `deps`,
`#logo` refers to a sibling.

## Sharing code

Rule files can load each other:

```python
load("//rules/common.star", "with_prefix")
load("helpers.star", "slugify")       # relative to this file
```

Editing a rule file, or anything it loads, invalidates the rules that use it.

## Discoverers

A discoverer finds tasks for `giant init`. It gets a `ctx` for the workspace root and returns
`{package: {task: entry}}`, where an entry is what would go in `giant.toml`:

```python,name=tools/discover.star
def helm(ctx):
    found = {}
    for chart in ctx.glob(["**/Chart.yaml"]):
        pkg = chart.removesuffix("/Chart.yaml")
        name = pkg.split("/")[-1]
        found[pkg] = {"deploy": "helm upgrade --install {} .".format(name)}
    return found
```

```toml,name=giant.toml
[workspace]
discover = ["//tools/discover.star:helm"]
```

`giant init` runs it after the built-in ones, and `giant init helm` runs it alone. If a tool it
needs may be missing, check with `ctx.which("helm")` and return nothing.

The built-in `cargo`, `go`, `node`, `docker` and `nix` come first, so `giant init go` picks the
built-in one even if yours has the same name. When two discoverers find a task with the same name
in the same package, the first one wins.

The [Starlark API](@/docs/reference/starlark.md) has everything `ctx` can do.
