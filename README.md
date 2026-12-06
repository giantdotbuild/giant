A task runner you can pick up in five minutes, that turns into a content-addressed build
tool when you need one. Write commands in `giant.toml`; add `inputs` and `outputs` to a task
and it only reruns when something it reads changes, restoring outputs from a cache otherwise.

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

## 🚀 Quick start

Build from source (Rust 1.85+):

```bash
cargo install --path .
```

Then, in any project:

```bash
giant init      # tasks guessed from Cargo.toml, go.mod, package.json, or wrapping a justfile/Makefile
giant           # list tasks
giant test      # run one
```

## Tasks

The smallest useful `giant.toml`:

```toml
[task]
test = "cargo test"
fmt = "cargo fmt"
```

A task can be a string or a table:

```toml
[task.deploy]
description = "Deploy to an environment"
args = ["env", "region=eu-north-1"]
deps = ["build"]
env = { RUST_LOG = "info" }
run = """
echo deploying to {{env}} in {{region}}
./scripts/deploy.sh "$1" "$2"
"""
```

- `giant deploy prod` binds `env=prod`, `region` takes its default. Values are substituted
  shell-quoted as `{{name}}` and also passed as `$1`, `$2`, `$@`. `*rest` and `+rest` declare
  variadic arguments.
- A task without `args` passes extra words on: with `test = "cargo test"`, `giant test parser`
  runs `cargo test parser`. If the script uses `$1` or `$@` itself, the words become those
  positional parameters instead.
- `giant fmt test` runs both, in that order. `deps` run in parallel where they can.
- `run` can be a list of commands; they run in sequence and stop at the first failure.
- With one task running, its process gets the terminal directly. With several, output is
  prefixed by task name, and a failing task's last lines are repeated at the end.

## Caching

Add `inputs` and the task becomes cached:

```toml
[task.proto]
run = "buf generate"
inputs = ["proto/**/*.proto", "buf.gen.yaml", "$BUF_VERSION"]
outputs = ["gen/"]
```

- The cache key covers the command, arguments, environment set in config, the content of every
  input file, `$VARIABLES` listed in `inputs`, and the outputs of cached dependencies.
- `!pattern` excludes files. `//path` is relative to the workspace root. Files ignored by
  `.gitignore` are skipped unless a pattern names their directory explicitly.
- On a hit, outputs are restored from the cache. When nothing changed on disk either, the task is
  reported as `up to date`.
- A dependency that reruns but produces identical outputs doesn't invalidate its dependents.
- `depfile = "out.d"` reads a Make-style dep file the command writes (`gcc -MD`, rustc's
  `--emit=dep-info`) to narrow the key to the files actually read.
- The cache lives in `~/.cache/giant` and is shared between checkouts. `giant cache gc` trims it
  (by default, entries unused for 30 days).

`giant why <task>` explains what would make a task run, and `giant log <task>` shows the output
of its last run. `giant watch <task>` reruns a task whenever the files it reads change.

## Rules

A task can name a rule instead of a command. Rules are Starlark functions that discover inputs
for you:

```toml
[task.build]
rule = "cargo_binary"
crate = "api"

[task.test]
rule = "cargo_test"
crate = "api"
```

Built in: `cargo_binary`, `cargo_test`, `go_binary`. Your own rules live in `.star` files:

```python
# rules/docs.star
def book(ctx):
    chapters = ctx.glob(["chapters/*.md"])
    return task(
        run = "pandoc {} -o {}".format(" ".join(chapters), ctx.attrs["out"]),
        inputs = chapters,
        outputs = [ctx.attrs["out"]],
    )
```

```toml
[task.book]
rule = "//rules/docs.star:book"
out = "book.pdf"
```

Rules can only touch the world through `ctx`: `read`, `exists`, `glob`, `env`, `run` and
`run_json`. Every call is recorded, and the rule is skipped on later runs unless one of those
results changed. `run`/`run_json` output is cached on the command and its `inputs`, so
`cargo metadata` or `go list` only run when the files they read change.

## Monorepos

Every directory with a `giant.toml` is a package. Mark the root with `[workspace]`.

```console
$ giant //svc/api:build      # a task in another package
$ giant //...:test           # every package's test task
$ giant affected --since main test --run
$ giant query 'rdeps(//libs/auth:build)'
$ giant graph //svc/api:build --format dot
```

- Bare names resolve in the package you're in, then the root.
- In `deps`, `//libs/auth` means the task with the same name in that package.

## Remote cache

Point the workspace at an HTTP cache and CI runs fill it for everyone:

```toml
[workspace.cache]
remote = "http://cache.internal:7878"
```

`giant cache serve --addr 0.0.0.0:7878` runs one. Any server that supports `GET` and `PUT`
works too.

## Events

`--events -` streams JSON lines (task started, cache hit or miss with reasons, output, finished)
for scripts and CI integrations. The terminal output is built on the same stream.

## Docs

- [giant.toml reference](docs/config.md)
- [Commands](docs/commands.md)
- [Rules](docs/rules.md)

## Status

Early. The config format and cache layout may still change. Not there yet: sandboxing (a task
can read files it didn't declare), a background daemon and remote execution. Only Linux is
tested so far.
