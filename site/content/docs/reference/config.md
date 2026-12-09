+++
title = "giant.toml"
description = "Every field in a giant.toml. Each directory with one is a package; the root one may have a [workspace] table."
weight = 1
+++

## [workspace]

Only in the root `giant.toml`.

```toml,name=giant.toml
[workspace]
shell = ["bash", "-euo", "pipefail", "-c"]   # default: ["sh", "-eu", "-c"]
jobs = 8                                     # default: number of CPUs
discover = ["//tools/discover.star:helm"]    # extra discoverers for giant init
inputs = [".nvmrc", "$RUSTFLAGS"]            # inputs of every cached task

[workspace.cache]
dir = ".cache/giant"                         # default: $GIANT_CACHE_DIR or ~/.cache/giant
remote = "http://cache.internal:7878"        # or "s3://bucket/prefix"; GIANT_REMOTE_CACHE overrides
upload = true                                # false: read only (GIANT_CACHE_UPLOAD overrides)
compilers = false                            # true: go, sccache and Gradle use the remote too (GIANT_CACHE_COMPILERS overrides)

[workspace.events]
sinks = ["file://.giant/events.jsonl"]
```

`[workspace] inputs` can't exclude with `!`.

## Package settings

Top-level keys, so they go above the first table:

```toml,name=svc/api/giant.toml
dotenv = ".env"                # KEY=VALUE lines loaded into this package's tasks
ignore_discovered = ["test"]   # tasks giant init shouldn't add ("*" for all)

[env]
RUST_LOG = "info"              # for every task in this package
```

The root package's `[env]` applies to every task in the workspace. Package env overrides root env,
and task env overrides both. Values expand `$NAME`, `${NAME}` and `${NAME:-default}` from the
`GIANT_*` variables, entries set earlier and the process environment. `$$` is a literal `$`.

## Tasks

A task is a command string or a table:

```toml
[task]
fmt = "cargo fmt"

[task.build]
description = "Build the server"
run = "cargo build --release"
```

| Field | Meaning |
|---|---|
| `run` | A script, or a list of steps run in order. A step that is a list runs without a shell: `[["docker", "build", "."]]` |
| `description` | The first line is shown by `giant list`, all of it by `giant <task> --help` (`desc` works too) |
| `deps` | Tasks to run first, by [label](@/docs/concepts/labels.md) |
| `args` | Named arguments: `name`, `name=default`, `*rest`, `+rest` |
| `choices` | Allowed values per argument: `{ env = ["staging", "prod"] }` |
| `confirm` | Ask before running, e.g. `"Deploy to {{env}}?"`. Fails without a terminal unless `--yes` |
| `env` | Environment variables for this task |
| `dir` | Working directory, relative to the package (`//` for the root) |
| `shell` | Overrides the workspace shell |
| `inputs` | Makes the task cached. Globs, `!excludes`, `$VARS` and `$PREFIX*` |
| `outputs` | Files and directories the task produces, restored on a cache hit |
| `tools` | Programs the task runs, each `name` or `name args`; see [Tools](@/docs/concepts/caching.md#tools) |
| `depfile` | A Make-style dep file the command writes, to narrow `inputs`. It narrows only the file types it lists |
| `exists` | A command that succeeds when the result already exists elsewhere, like an image in a registry. Checked on a cache miss; see [Results kept elsewhere](@/docs/concepts/caching.md#results-kept-elsewhere) |
| `batch` | `{ group, run, each, after, id, failed }`: tasks of one group that miss the cache together run as one command: `run`, each task's `each`, then `after`. `failed` reads which tasks failed from the output; see [Batches](@/docs/concepts/caching.md#batches) |
| `cache` | `false` to always run, even with inputs or a rule that caches; for live or flaky tests |
| `interactive` | Attach the terminal and run alone |
| `cpus` | `-j` slots the task takes: a number, or `"all"` to run alone |
| `hidden` | Leave out of `giant list` (so do names starting with `_`) |
| `aliases` | Other names for the task |
| `rule` | Compute the task with a [rule](@/docs/reference/rules.md); other fields go to the rule |

A task with `outputs` needs `inputs`, since only cached tasks have outputs to restore. A task with
`exists` needs `inputs` and no `outputs`, and one with `batch` needs `inputs`.

## Environment of a running task

- `GIANT_ROOT`: absolute workspace root
- `GIANT_PACKAGE`: package path, like `svc/api` (empty for the root)
- `GIANT_PACKAGE_DIR`: absolute package directory
- `GIANT_TASK`: the task's label, like `//svc/api:build`
- `GIANT_KEY`: the cache key, for cached tasks. It changes whenever an input does
- `GIANT_JOBS`: the run's `-j`, for a tool's own `-j`. Tools that read the jobserver stay
  within it; for one that doesn't, set `cpus = "all"` as well
- `GIANT_REMOTE_CACHE` and `GIANT_CACHE_UPLOAD` (`1` or `0`): with `compilers = true`, where the
  remote cache is and whether to write to it, for tools with a cache of their own, like Gradle

Tasks also get a make jobserver in `MAKEFLAGS` and `CARGO_MAKEFLAGS`.

## Arguments

`{{name}}` is replaced with the value, shell-quoted in scripts. In an argument list, an item that
is only `{{name}}` becomes one item per value, and the same goes for `inputs` and `outputs`.
Values are also passed as positional parameters (`$1`, `$@`). `{{root}}` and `{{dir}}` expand to
the workspace and package directories in commands.

A task without `args` takes the rest of the command line, unless the next word is another task;
`--` forces the rest to be arguments. If the script uses positional parameters the words go there,
otherwise they're appended to the last command. A `$1` meant for awk or sed counts too, so then
write `"$@"` where the words should go.

## Inputs and outputs

- Paths are relative to the package; `//` makes them workspace-relative.
- A plain path matches a file, or everything in a directory of that name.
- `!pattern` excludes. A task's own outputs are always excluded.
- Files ignored by `.gitignore` are skipped when a glob finds them, but a pattern naming an
  ignored directory (`gen/**`) still sees its files.
- `inputs = []` is valid: the key is the command and the dependencies' outputs.
- Patterns can't point outside the workspace.
