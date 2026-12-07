# Rules

A rule computes a task's command, inputs and outputs, usually by asking the project's own tools.
Rules are written in [Starlark](https://github.com/bazelbuild/starlark/blob/master/spec.md), a
small deterministic dialect of Python.

```toml
[task.api]
rule = "cargo_binary"
crate = "api"
```

Any field other than the standard task fields is passed to the rule in `ctx.attrs`. Fields you
set in `giant.toml` (`run`, `inputs`, `outputs`, `depfile`, `dir`, `description`) override the
rule's; `deps` and `env` are combined.

## Built-in rules

| Rule | Attributes | What it does |
|---|---|---|
| `cargo_binary` | `crate` (task name), `bin` (crate), `profile` (`release`) | `cargo build -p crate --bin bin`. Inputs: the crate and every local crate it depends on, from `cargo metadata`. Uses cargo's dep file. |
| `cargo_test` | `crate` (task name) | `cargo test -p crate`, cached while the same files are unchanged |
| `go_binary` | `package` (`.`), `out` (`bin/<task name>`) | `go build -o out package`. Inputs: the Go files of every main-module package it imports, from `go list -deps`. |

## Writing a rule

```python
# rules/site.star
def site(ctx):
    pages = ctx.glob(["content/**/*.md"])
    theme = ctx.attrs.get("theme", "default")
    return task(
        description = "Build the site with the {} theme".format(theme),
        run = "zola build --output-dir public",
        inputs = pages + ["config.toml", "themes/" + theme + "/"],
        outputs = ["public/"],
    )
```

```toml
[task.site]
rule = "//rules/site.star:site"
theme = "even"
```

A rule reference is `path/to/file.star:function`, relative to the package or, with `//`, to the
workspace root. Bare names are built-in rules. Rule files can `load()` each other:

```python
load("//rules/common.star", "with_prefix")
load("helpers.star", "slugify")       # relative to this file
```

The function receives `ctx` and returns `task(...)` with the same fields as a task in
`giant.toml`.

Prefer argument lists for `run` in rules: `run = [["cargo", "build", "-p", crate]]` runs without
a shell, so file names with spaces or quotes can't break the command. Extra words from the
command line are appended as separate arguments.

### Several tasks

A rule can return a list of tasks, so each piece is cached on its own. Give the extra ones a
`name`; `name = "logo"` on the task `assets` becomes `assets#logo`. In `deps`, `#logo` refers
to a sibling.

```python
def images(ctx):
    tasks = []
    for src in ctx.glob(["img/*.png"]):
        name = src.removeprefix("img/").removesuffix(".png")
        tasks.append(task(
            name = name,
            run = [["pngquant", src, "-o", "out/{}.png".format(name)]],
            inputs = [src],
            outputs = ["out/{}.png".format(name)],
        ))
    return tasks
```

`giant assets` runs them all; a changed image reruns only its own task. The one task without
a `name`, if any, is `assets` itself; without one, `assets` just depends on all the others.
`giant assets#logo` runs a single piece. Generated tasks don't show up in `giant list`.

### ctx

| Member | |
|---|---|
| `ctx.name` | The task name |
| `ctx.package` | The package path (`""` for the root) |
| `ctx.attrs` | Extra fields from `giant.toml`, as a dict |
| `ctx.read(path)` | File contents |
| `ctx.exists(path)` | Whether a file exists |
| `ctx.glob(include, exclude = [])` | Matching files, relative to the package |
| `ctx.env(name, default = "")` | An environment variable |
| `ctx.run(cmd, inputs = [])` | Run a command in the package directory, return stdout |
| `ctx.run_json(cmd, inputs = [])` | Same, parsed as JSON (a stream of JSON values becomes a list) |
| `relpath(path)` | An absolute path inside the workspace, as rules write paths |

Paths are relative to the package; `//` makes them workspace-relative. The usual Starlark
builtins are there, plus `struct`, `json`, `map`, `filter` and `print`.

## Caching rules

Rules only touch the world through `ctx`, and every call is recorded with what it saw. The next
time the task is needed, giant checks those recordings: if no file, glob, environment variable or
command input changed, the stored result is used without running Starlark. Editing the rule file
(or anything it loads) also invalidates it.

`ctx.run` and `ctx.run_json` are cached on the command and the content of their `inputs`, in the
same cache as tasks. Declare what the command reads in `inputs`; that's what keeps
`cargo metadata` from running on every invocation.
