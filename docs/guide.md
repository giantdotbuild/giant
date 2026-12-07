# Guide

This walks through setting giant up in a project, from the first task to a monorepo with a
shared cache. The [reference](config.md) has every field. This is the tour.

## Install

There are no releases yet, so build it from source (Rust 1.85+):

From a clone of the repo:

```bash
cargo install --path . --locked
```

Or with Nix, `nix profile install .` (or `nix run . -- --help` to try it first).

Shell completion is worth setting up early, since it completes task names with their
descriptions:

```bash
giant completions zsh > ~/.zfunc/_giant    # also bash, fish and nu, see commands.md
```

## Your first giant.toml

In an existing project, run `giant init`. It looks at what's there and writes a `giant.toml`:

```console
$ giant init
created /home/me/src/shop/giant.toml
added //crates/api:apid
added //crates/api:test
added //crates/core:test
run `giant` to see your tasks
```

If there's a justfile or Makefile, init wraps its recipes instead of guessing, so `giant deploy
prod` runs `just deploy prod`. That's a reasonable way to start: move recipes over one at a
time when you want caching or parallel deps.

You can also write one by hand. Like this:

```toml
[workspace]

[task]
fmt = "cargo fmt"
test = "cargo test"
```

```console
$ giant
  fmt
  test
```

`giant` on its own lists tasks. `giant test parser` runs `cargo test parser`, since words after
the task name are passed on. `giant fmt test` runs both, in that order.

## Bigger tasks

A task can be a table with a description, dependencies, arguments and environment:

```toml
[task.deploy]
description = "Deploy to an environment"
args = ["env", "region=eu-north-1"]
deps = ["build"]
env = { RUST_LOG = "info" }
run = "./scripts/deploy.sh {{env}} {{region}}"
```

`giant deploy prod` runs `build` first, then the script with `env=prod` and the default
region. Values are shell-quoted when they're substituted. When a command doesn't need a shell,
an argument list avoids quoting entirely:

```toml
[task.image]
args = ["tag"]
run = [["docker", "build", "-t", "{{tag}}", "."]]
```

## Making a task cached

So far this is a task runner. The interesting bit is `inputs`:

```toml
[task.proto]
run = "buf generate"
inputs = ["proto/**/*.proto", "buf.gen.yaml"]
outputs = ["gen/"]
```

Now `giant proto` hashes the files matching `inputs` together with the command. If nothing
changed since the last successful run, it doesn't run, and if `gen/` was deleted or edited it's
restored from the cache. Something like:

```console
$ giant proto
$ buf generate
✓ proto 412ms (no previous run)
$ giant proto
≡ proto up to date
$ rm -rf gen && giant proto
≡ proto cached
```

The `◆` in `giant` listings marks cached tasks.

A few things to keep in mind:

- The cache is only as good as `inputs`. A task that reads a file it doesn't declare can get a
  stale hit. When unsure, declare a whole directory.
- Arguments work in `inputs` and `outputs` too: `outputs = ["target/{{profile}}/app"]` keeps
  each profile's output in its own place, and each is cached separately.
  An item that is only `{{files}}` becomes one input per value.
- `$VARS` in `inputs` add environment variables to the key: `inputs = ["src/**", "$TARGET"]`.
- Toolchain files belong in `[workspace] inputs` (`devenv.lock`, `flake.lock`,
  `rust-toolchain.toml`), so upgrading the compiler invalidates everything. `giant init` adds
  the ones it finds.
- Only successful runs are cached, and declared outputs must exist afterwards.
- `giant why proto` tells you what would make it run, and `giant log proto` shows the last
  run's output, even when it was a cache hit.

## Letting rules work out the inputs

Writing input lists for a Rust crate by hand is tedious and easy to get wrong (a local crate
it depends on changes, and the cache doesn't notice). Rules ask the tool instead:

```toml
[task.build]
rule = "cargo_binary"
crate = "api"
```

`cargo_binary` runs `cargo metadata` to find the crate and every local crate it depends on, and
uses those as inputs, plus cargo's own dep file. `go_binary` does the same with `go list`. The
discovery commands are cached too, so they only run when a `Cargo.toml` or `go.mod` changes.

You can write your own in Starlark (basically a small Python). See [rules](rules.md).

## A monorepo

Every directory with a `giant.toml` is a package. The root one has `[workspace]`. A typical
layout:

```text
shop/
  giant.toml              [workspace], repo-wide tasks (fmt, lint, check)
  crates/api/giant.toml   the api binary and its tests
  crates/core/giant.toml
  services/web/giant.toml
  deploy/giant.toml       tasks that depend on the others
```

I'd put a `giant.toml` next to each thing you build (a crate, a Go command, an app) rather than
one big file at the root. It keeps tasks close to the code and makes `affected` precise.

Tasks refer to each other by label:

```toml
# deploy/giant.toml
[task.deploy]
deps = ["//crates/api:build", "//services/web:build"]
run = "./deploy.sh"
```

And from the command line:

```bash
giant //crates/api:build       # one task anywhere
giant //...:test               # `test` in every package
giant affected --since main test --run
```

Bare names resolve in the package you're standing in, then the root, so `giant fmt` works from
anywhere and `giant test` inside `crates/api` runs that crate's tests.

## Keeping it up to date with init

`giant init` is safe to rerun. It adds tasks for new crates, binaries and scripts, and doesn't
touch anything that's already there. In CI, `giant init --check` fails when something is
missing, or when a rule task is broken because its code was moved or deleted.

If you delete a generated task on purpose, list it so init doesn't add it back:

```toml
ignore_discovered = ["test"]    # or ["*"] to skip this package entirely

[task.apid]
rule = "cargo_binary"
crate = "api"
bin = "apid"
```

It's a top-level key, so it goes above the first `[table]`.

For things giant doesn't know about (Helm charts, Terraform modules, whatever your repo has),
you can write a discoverer in Starlark. See [rules](rules.md#discoverers).

## Sharing the cache

Locally the cache lives in `~/.cache/giant` and is shared between checkouts. To share it with
CI and your colleagues, point the workspace at a remote:

```toml
[workspace.cache]
remote = "http://cache.internal:7878"
```

[Operations](operations.md) covers running the cache server and setting up CI.

## Where to go next

- [Commands](commands.md) - every command and flag
- [giant.toml reference](config.md)
- [Rules](rules.md) - built-in rules, writing your own, discoverers
- [Operations](operations.md) - CI, the cache, troubleshooting
- [Why giant](why.md) - and how it compares to Bazel, just and friends
