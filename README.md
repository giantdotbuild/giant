giant is a task runner that grows into a build tool. It starts out about as simple as just:
commands in a `giant.toml`. When a task gets slow, tell giant what it reads and writes, and it
only reruns when those files change, restoring outputs from a cache (shared with CI, if you
like) otherwise.

```console
$ giant
  build  Build the release binary ◆
  check  Everything CI runs
  fmt    Format the code
  test   Run all tests ◆

$ giant check
≡ test      up to date
✓ fmt-check 66ms
lint      │     Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.05s
✓ lint      85ms
done 2 ran, 1 cached in 85ms

$ giant why build
build: will run
  - file src/exec.rs changed
```

## Why

Because I kept outgrowing justfiles. Once a repo has a few services, `just test` running
everything every time gets old, and the alternative, Bazel or Buck2, asks for a lot of setup
before it gives anything back. giant is meant for the space in between: monorepos of a handful
of services and a few gigabytes, where five-minute onboarding and fast no-op runs matter more
than hermetic sandboxing.

[Why giant](https://giant.build/why/) has the longer version and how it compares to Bazel, Buck2, Nx, Pants,
just and make.

## 🚀 Quick start

Download a [release](https://github.com/giantdotbuild/giant/releases) (static on Linux, also for
macOS), for example on Linux x86_64:

```bash
curl -fsSL https://github.com/giantdotbuild/giant/releases/latest/download/giant-x86_64-unknown-linux-musl.tar.gz | tar xz
```

Or build it with Rust 1.89+, `cargo install --locked --git https://github.com/giantdotbuild/giant`.
If you happen to use Nix, there's a flake: `nix profile install github:giantdotbuild/giant`.

Then, in a project:

```bash
giant init      # finds crates, Go binaries, npm scripts, Dockerfiles and flakes, or wraps a justfile/Makefile
giant           # list tasks
giant test      # run one
```

`giant init` is safe to rerun. It adds tasks for new code and leaves the ones you've edited
alone.

## Tasks

The smallest useful `giant.toml`:

```toml
[task]
test = "cargo test"
fmt = "cargo fmt"
```

`giant test parser` runs `cargo test parser`, and `giant fmt test` runs both. Bigger tasks are
tables:

```toml
[task.deploy]
description = "Deploy to an environment"
args = ["env", "region=eu-north-1"]
deps = ["build"]
run = "./scripts/deploy.sh {{env}} {{region}}"
```

## Caching

Add `inputs` and a task becomes cached:

```toml
[task.proto]
run = "buf generate"
inputs = ["proto/**/*.proto", "buf.gen.yaml"]
outputs = ["gen/"]
```

The key is the command plus the content of every input. If it matches a previous run, giant
skips the task and restores `gen/` from the cache. Dependencies that rerun but produce the same
outputs don't invalidate what comes after them.

## Rules

Writing input lists by hand gets old fast, so rules work them out by asking your tools:

```toml
[task.build]
rule = "cargo_binary"
crate = "api"
```

That runs `cargo metadata` to find the crate and every local crate it depends on. There's
`cargo_test` and `go_binary` too, and you can write your own in Starlark. Rules can return
several tasks, so one rule can turn a directory of images into one cached task per image.

## Monorepos

Every directory with a `giant.toml` is a package, and tasks refer to each other by label:

```console
$ giant //svc/api:build                     # a task in another package
$ giant //...:test                          # every package's test task
$ giant affected --since main test --run    # only what the change touches
$ giant graph //svc/api:build --format dot
```

## Other bits

- While several tasks run, a live status shows each one with its latest output line, and only
  failing tasks print their output. Off a terminal it's a line per task plus failures, so CI
  and agent logs stay short (`--stream` prints everything).
- `giant watch test` reruns a task when the files it reads change.
- `-j 8` is shared with `make` and `cargo` through a jobserver, so nested builds don't
  oversubscribe the machine.
- `giant cache serve` runs a remote cache. CI fills it, and everyone else gets cache hits.
- `--events -` streams JSON lines for CI dashboards and scripts.
- Shell completion for bash, zsh, fish and nu.

## Docs

The docs live at [giant.build](https://giant.build/docs/), and their source is in [site/](site/):

- [Your first tasks](https://giant.build/docs/start/first-tasks/) - from `giant init` to a cached run
- [Caching](https://giant.build/docs/concepts/caching/) - inputs, outputs and what goes into a key
- [Sharing a cache](https://giant.build/docs/guides/remote-cache/) and [CI](https://giant.build/docs/guides/ci/)
- [giant.toml](https://giant.build/docs/reference/config/), [rules](https://giant.build/docs/reference/rules/) and [CLI](https://giant.build/docs/reference/cli/) reference

## Status

It's early days, so expect rough edges, and the config format and cache layout may still
change. There's no sandboxing (a task can read files it didn't declare) and no remote
execution, and CI tests Linux and macOS. That said, giant builds itself.

Credit where it's due: [just](https://github.com/casey/just) for the argument syntax, Bazel
and Buck2 for labels and Starlark, Pants for the idea behind `giant init`, and GNU make for the
jobserver. I appreciate all feedback. If there's a problem, open an issue or pull request.
Thanks!

## License

Apache 2.0, see [LICENSE](LICENSE).
