+++
title = "Tasks"
description = "A task is a named command in a giant.toml. It can take arguments, depend on other tasks and set its own environment."
weight = 1
+++

## Strings and tables

The short form is a string:

```toml,name=giant.toml
[task]
fmt = "cargo fmt"
```

Anything more goes in a table:

```toml,name=giant.toml
[task.deploy]
description = "Deploy to an environment"
args = ["env", "region=eu-north-1"]
deps = ["build"]
env = { RUST_LOG = "info" }
run = "./scripts/deploy.sh {{env}} {{region}}"
```

`giant deploy prod` runs `build` first, then the script with `env=prod` and the default region.

For tasks you don't want to get wrong, limit the values and ask first:

```toml,name=giant.toml
[task.deploy]
args = ["env"]
choices = { env = ["staging", "prod"] }
confirm = "Deploy to {{env}}?"
run = "./scripts/deploy.sh {{env}}"
```

`giant deploy prdo` fails before anything runs, and `giant deploy prod` asks first. Without a
terminal there's nobody to ask, so it fails unless you pass `--yes`, which is what CI does.

Write descriptions for tasks whose names don't explain them. The first line shows up in `giant`,
and `giant deploy --help` prints the whole thing along with the arguments and the command, so the
rest is a good place for what it does and when you'd want it:

```toml
[task.chaos]
description = """
Kill and restart Postgres while a workload runs

Checks that the store recovers without losing acknowledged writes. Takes a few
minutes, and needs Docker.
"""
run = "cargo run --release --bin chaos"
```

## Running commands

`run` is a script, run with the workspace shell (`sh -eu -c` unless you change it), or a list of
steps run in order, stopping at the first failure. A step that is itself a list runs without a
shell, which saves you from quoting:

```toml
[task.image]
args = ["tag"]
run = [["docker", "build", "-t", "{{tag}}", "."]]
```

Scripts run in the package directory. `GIANT_ROOT`, `GIANT_PACKAGE`, `GIANT_PACKAGE_DIR` and
`GIANT_TASK` are set for them.

## Arguments

`args` declares named arguments. `name` is required, `name=default` is optional, and `*name` or
`+name` take the rest (zero or more, one or more):

```toml
[task.deploy]
args = ["env", "region=eu-north-1", "*extra"]
run = "deploy --env {{env}} --region {{region}} {{extra}}"
```

`{{name}}` is replaced with the value, quoted for the shell, so values with spaces or `$` are
fine, also inside `"..."` or `'...'` (`echo "Hello {{name}}"`). Unknown names
are an error, but anything else in braces (Go and Helm templates' `{{ .Values }}`) is left alone.
If you've used just, this is its syntax, borrowed with thanks.

A task without `args` takes the rest of the command line, so `giant test parser` runs
`cargo test parser` for `test = "cargo test"`.

## Dependencies

`deps` lists tasks to run first. They run in parallel, and each runs once per invocation however
many tasks depend on it:

```toml
deps = ["gen", "//libs/auth:build", "migrate up"]
```

That's a task in this package, one in another package (see [labels](@/docs/concepts/labels.md)),
and a task with an argument. Tasks named on the command line run in the order you give them. To
run several side by side, give one task `deps` on all of them.

## Environment

`env` on a task, `[env]` in a package, and `[env]` in the root package (which applies everywhere)
are merged, most specific first. Values can refer to other variables with `$NAME` or
`${NAME:-default}`. `dotenv = ".env"` loads a file into a package's tasks.

## A few more fields

- `interactive = true` attaches the terminal and runs the task alone (a REPL, a dev server).
- `cpus = 4` or `cpus = "all"` takes more than one of the `-j` slots, for tools that parallelize
  on their own.
- `hidden = true`, or a name starting with `_`, keeps a task out of `giant list`.
- `aliases = ["b"]` gives it more names.

The [giant.toml reference](@/docs/reference/config.md) has the full list.
