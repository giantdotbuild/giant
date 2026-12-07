+++
title = "Labels"
description = "Tasks refer to each other, and you refer to them on the command line, by label: a package path and a task name."
weight = 2
+++

## The forms

The label of the `build` task in `libs/auth` is `//libs/auth:build`. `//` is the workspace root.

| Pattern | Means |
|---|---|
| `build` | `build` in this package, else in the root |
| `:build` | `build` in this package |
| `//libs/auth:build` | a task in another package |
| `../shared:build` | relative to this package |
| `//libs/auth` | in `deps`: the task with the same name in that package |
| `//svc/...:test` | `test` in every package under `svc` |
| `//...:test` | `test` in every package |

## In deps

A task in `deploy/giant.toml` that needs two builds from elsewhere:

```toml,name=deploy/giant.toml
[task.deploy]
deps = ["//crates/api:build", "//services/web:build"]
run = "./deploy.sh"
```

`//libs/auth` on its own, inside a task called `build`, means `//libs/auth:build`, which reads
nicely for chains of builds.

A pattern in `deps` skips the task itself, so a root task like this runs every other package's
`test` (it's what `giant init` writes for a Rust workspace):

```toml,name=giant.toml
[task.test]
deps = ["//...:test"]
```

## On the command line

```console
$ giant //crates/api:build
$ giant //...:test
$ giant //svc/...:lint
```

`giant //svc/api` on its own lists that package's tasks, the same as `giant` inside its
directory. `giant query` and `giant graph` take a package on its own too, meaning every task in it.

To run several tasks in one package, let the shell expand them:

```console
$ giant //crates/api:{lint,test}
```

## Generated tasks

A [rule](@/docs/concepts/rules.md) can return several tasks. The extra ones get a `#` suffix:
`assets#logo` is the `logo` piece of the `assets` task.
