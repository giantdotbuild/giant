+++
title = "Node workspaces"
description = "Cached builds, tests and type checks per package, in npm, pnpm, yarn and bun workspaces."
weight = 3
+++

## Set it up

```console
$ giant init node
added //packages/app:build
added //packages/app:test
added //packages/ui:build
added //packages/ui:dev
```

Every `package.json` script becomes a task, run with the package manager whose lock file is
nearest. In a workspace (`workspaces` in `package.json`, or `pnpm-workspace.yaml`) only
members get tasks, so templates and test fixtures are left out.
`build`, `test`, `lint`, `typecheck` and `check` are cached:

```toml,name=packages/app/giant.toml
[task]
dev = "pnpm run dev"

[task.build]
rule = "node_script"
outputs = ["dist"]

[task.test]
rule = "node_script"
```

## What's cached

A `node_script` task reruns when a file in its package changes, when the lock file changes, or
when a local package it depends on changes. It runs after the `build` scripts of those packages,
so `test` in `app` sees `ui` built.

A `build` is cached when the package's entry points (`main`, `module`, `types`, `exports`, `bin`
or `files`) name a build directory such as `dist` or `lib`. That directory becomes the output and
comes back from the cache on a hit. A directory with files git doesn't ignore is source, so it
never counts. If your build writes somewhere else, set `outputs` yourself:

```toml
[task.build]
rule = "node_script"
outputs = ["public/build"]
```

Scripts that watch, serve or change files, like `dev`, `start`, `format` and `lint:fix`, stay
plain commands that always run.
