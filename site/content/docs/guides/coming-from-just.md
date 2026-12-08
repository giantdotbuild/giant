+++
title = "Coming from just or make"
description = "Keep your recipes, wrap them on day one, and move them over when you want caching or parallel deps."
weight = 12
+++

## Wrap first

In a repo with a justfile or Makefile, `giant init` wraps its recipes:

```toml,name=giant.toml
# From the justfile: `giant <name> [args]` runs `just <name> [args]`.
# Move commands in here over time to get caching and parallel deps.
[task]
build = "just build"
deploy = "just deploy"
```

Nothing changes for anyone who keeps typing `just`. That's a reasonable way to start: move recipes
over one at a time, when one gets slow enough to be worth caching.

When a discoverer finds a cached task under a wrapped recipe's name, like `test` in a Python or
Node project, init says so instead of replacing your recipe:

```console
$ giant init
note: //:test is a plain command; delete it for the cached one giant init found, or add it to ignore_discovered
```

## What carries over

The argument syntax is just's (`{{name}}`, `name=default`, `*rest`, `+rest`), so most recipes move
over with little more than a copy:

```toml,name=giant.toml
[task.deploy]
args = ["env", "region=eu-north-1"]
deps = ["build"]
run = "./scripts/deploy.sh {{env}} {{region}}"
```

What just doesn't try to do is skip work, and that's what giant adds: give a task `inputs` and
it's cached by content, with outputs restored. Dependencies run in parallel.

## From make

make decides on timestamps, which works until a checkout or a cache restore touches files.
giant hashes content instead. It also hands make's jobserver to the tools it runs, so `make`,
`ninja` and `cargo` under giant share one `-j` budget. Credit to GNU make for that protocol.

## When to stay

If all you want is a list of commands with arguments, just is probably the better fit. It's a
really good command runner, and it's what giant borrowed from in the first place.
