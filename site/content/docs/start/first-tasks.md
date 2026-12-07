+++
title = "Your first tasks"
description = "Run giant init in a project you already have, look at what it found, and run something."
weight = 2
+++

## Let init write it

In an existing project, run `giant init`. It looks at what's there and writes `giant.toml` files.
Here's a small Rust workspace with four crates and a Dockerfile:

```console
$ giant init
created /home/me/src/shop/giant.toml
added .giant/ to .gitignore
added //crates/api:api
added //crates/api:image
added //crates/api:lint
added //crates/api:test
added //crates/auth:lint
added //crates/auth:test
added //crates/core:lint
added //crates/core:test
added //crates/worker:lint
added //crates/worker:test
added //crates/worker:worker
run `giant` to see your tasks
```

It found the binaries, a test and a clippy task per crate, and an image task that builds after
the `api` binary. Go modules, npm scripts and Nix flakes are found the same way. If the project
has a justfile or Makefile, init wraps its recipes instead, so `giant deploy prod` runs
`just deploy prod` until you move things over.

`giant init` is safe to rerun. It only adds tasks that aren't there yet, and keeps your edits and
comments.

## List and run

`giant` on its own lists the tasks in the package you're in, followed by the other packages and
their task names. `giant list --all` lists everything in full:

```console
$ giant list --all
//
  fmt  Format the code

//crates/api
  api    cargo_binary ◆
  image  Build the api image
  lint   cargo_clippy ◆
  test   cargo_test ◆
```

The `◆` marks cached tasks. Run one by name, or by label from anywhere:

```console
$ giant fmt
$ giant //crates/api:test
$ giant //...:test
```

`//...:test` runs `test` in every package. The second time, nothing has changed, so nothing
runs:

```console
$ giant //...:test
≡ crates/api:test    up to date
≡ crates/auth:test   up to date
≡ crates/core:test   up to date
≡ crates/worker:test up to date
done 4 cached in 16ms
```

## Write one by hand

Tasks are just commands, so the smallest useful `giant.toml` is this:

```toml,name=giant.toml
[workspace]

[task]
fmt = "cargo fmt"
test = "cargo test"
```

Words after the task name are passed on, so `giant test parser` runs `cargo test parser`.
`giant fmt test` runs both, in that order.

## Next

- [Tasks](@/docs/concepts/tasks.md) covers arguments, dependencies and environment.
- [Caching](@/docs/concepts/caching.md) is where giant stops being only a task runner.
