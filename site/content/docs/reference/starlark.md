+++
title = "Starlark API"
description = "What a rule or discoverer can call. Rules get a ctx and return task(...)."
weight = 3
+++

## task()

Returns a task. It takes the same fields as a task in `giant.toml` (`run`, `inputs`, `outputs`,
`deps`, `env`, `depfile`, `dir`, `exists`, `description` and so on), plus `name` when a rule
returns several:

```python
return task(
    description = "go build " + pkg,
    run = [["go", "build", "-o", out, pkg]],
    inputs = inputs,
    outputs = [out],
)
```

A rule returns one `task(...)` or a list of them.

## ctx

| Member | |
|---|---|
| `ctx.name` | The task name |
| `ctx.package` | The package path (`""` for the root) |
| `ctx.attrs` | Extra fields from `giant.toml`, as a dict |
| `ctx.read(path)` | File contents |
| `ctx.read_json(path)` | A JSON file, parsed; a leading byte order mark is skipped |
| `ctx.read_toml(path)` | A TOML file, parsed |
| `ctx.exists(path)` | Whether a file exists |
| `ctx.glob(include, exclude = [])` | Matching files, relative to the package |
| `ctx.env(name, default = "")` | An environment variable |
| `ctx.which(name)` | Whether a program is on `PATH` |
| `ctx.run(cmd, inputs = [], env = [], dir = "")` | Run a command in `dir` (the package directory by default) and return stdout |
| `ctx.run_json(cmd, inputs = [], env = [], dir = "")` | The same, parsed as JSON (a stream of JSON values becomes a list) |

Paths are relative to the package; `//` makes them workspace-relative. Everything `ctx` reads is
recorded, and a rule only runs again when something it read changes. `ctx.run` results are cached
on the command, its directory, the content of `inputs`, the workspace path, `PATH`, and the values
of the variables named in `env` (say `["CARGO_TARGET_DIR"]`). Rules in different packages that run
the same command in the same `dir`, such as `"//"`, share one result.

## Other globals

| Name | |
|---|---|
| `relpath(path)` | An absolute path inside the workspace, as a package-relative path. Useful with paths tools print, like `cargo metadata`'s |
| `inside(path)` | Whether an absolute path is inside the workspace, so `relpath` would work |
| `fail(msg)` | Stop with an error. `giant init` reports rule tasks that fail as broken |
| `struct`, `json`, `map`, `filter`, `print` | As in Starlark's standard library |

The usual Starlark builtins (`len`, `sorted`, string methods and so on) are there too.

## load()

```python
load("//rules/common.star", "with_prefix")
load("helpers.star", "slugify")       # relative to this file
```

## Discoverers

A discoverer has the same `ctx`, for the workspace root, and returns `{package: {task: entry}}`.
An entry is a command string or a dict, as the task would be written in `giant.toml`.
