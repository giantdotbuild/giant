# giant.toml reference

Every directory with a `giant.toml` is a package. The root one may contain a `[workspace]`
table; nested ones may not.

## Finding the workspace

giant walks up from the current directory. The root is the nearest `giant.toml` with a
`[workspace]` table, or else the outermost `giant.toml`. The search stops at a repository root
(a directory containing `.git` or `.jj`).

## `[workspace]`

```toml
[workspace]
shell = ["bash", "-euo", "pipefail", "-c"]   # default: ["sh", "-eu", "-c"]
jobs = 8                                     # default: number of CPUs
discover = ["//tools/discover.star:helm"]     # extra discoverers for `giant init`
inputs = ["devenv.lock", "$RUSTFLAGS"]      # inputs of every cached task (init adds lock files)

[workspace.cache]
dir = ".cache/giant"                         # default: $GIANT_CACHE_DIR or ~/.cache/giant
remote = "http://cache.internal:7878"        # GIANT_REMOTE_CACHE overrides
upload = true                                # false: read only (GIANT_CACHE_UPLOAD overrides)

[workspace.events]
sinks = ["file://.giant/events.jsonl"]
```

## Package settings

```toml
dotenv = ".env"            # KEY=VALUE lines loaded into this package's tasks
ignore_discovered = ["test"]   # tasks `giant init` shouldn't add (`"*"` for all)

[env]
RUST_LOG = "info"          # for every task in this package
```

The root package's `[env]` applies to every task in the workspace. Package env overrides root
env; task env overrides both.

Values can refer to other variables: `$NAME`, `${NAME}` and `${NAME:-default}` expand from the
`GIANT_*` variables below, entries set earlier (root before package before task) and the
process environment. `$$` is a literal `$`.

## Tasks

A task is a command string or a table.

```toml
[task]
fmt = "cargo fmt"

[task.build]
description = "Build the server"
run = "cargo build --release"
```

| Field | Meaning |
|---|---|
| `run` | A script, or a list of steps run in order (stops at the first failure). A step that is itself a list is an argument list, run without a shell: `run = [["docker", "build", "-t", "{{tag}}", "."]]` |
| `description` / `desc` | Shown by `giant list` |
| `deps` | Tasks to run first (see below) |
| `args` | Named arguments (see below) |
| `env` | Environment variables for this task |
| `dir` | Working directory, relative to the package (`//` for the root) |
| `shell` | Overrides the workspace shell |
| `inputs` | Makes the task cached (see below) |
| `outputs` | Files and directories the task produces |
| `depfile` | Make-style dep file the command writes |
| `interactive` | Attach the terminal and run alone |
| `cpus` | How many of the `-j` slots the task takes: a number, or `"all"` to run alone. For tools that parallelize internally but don't use a jobserver, like `go build` |
| `hidden` | Leave out of `giant list` (so do names starting with `_`) |
| `aliases` | Other names for the task |
| `rule` | Compute the task with a Starlark rule (see [rules.md](rules.md)) |

Scripts run in the package directory with the workspace shell. These variables are set:

- `GIANT_ROOT`: absolute workspace root
- `GIANT_PACKAGE`: package path, e.g. `svc/api` (empty for the root)
- `GIANT_PACKAGE_DIR`: absolute package directory
- `GIANT_TASK`: the task's label, e.g. `//svc/api:build`

### Arguments

```toml
[task.deploy]
args = ["env", "region=eu-north-1", "*extra"]
run = "deploy --env {{env}} --region {{region}} {{extra}}"
```

- `name`: required
- `name=default`: optional
- `*name`: zero or more trailing values; `+name`: one or more

`{{name}}` is replaced with the shell-quoted value. Values are also passed as positional
parameters (`$1`, `$@`). `{{root}}` and `{{dir}}` expand to the workspace and package
directories. Unknown `{{names}}` are an error; anything else in braces (like Go templates'
`{{ .Values }}`) is left alone.

A task without `args` takes the rest of the command line, unless the next word is another task;
`--` forces the rest to be arguments. If the script refers to positional parameters (`$1`,
`$@`, `$*`, `$#`) the words are passed that way; otherwise they are appended, shell-quoted, to
the last command, so `giant test parser` runs `cargo test parser` for `test = "cargo test"`.

### Dependencies

```toml
deps = ["gen", ":lint", "//libs/auth:build", "//libs/auth", "migrate up"]
```

- `gen`, `:lint`: tasks in this package
- `//libs/auth:build`: a task in another package
- `//libs/auth`: the task with the same name in that package
- `../shared:build`: relative to this package
- `//...:test`: that task in every package below
- `migrate up`: a task with arguments

Deps run in parallel, before the task. Tasks named on the command line run in the order given.

### Caching

A task with `inputs` is cached. Its key is a hash of:

- the command, shell, arguments and working directory
- the environment set by config (values hashed)
- the content of every file matching `inputs`
- the value of each `$VAR` in `inputs`
- the output digest of each cached dependency

```toml
[task.bundle]
run = "esbuild src/index.ts --bundle --outdir=dist"
inputs = ["src/**/*.ts", "package.json", "!src/**/*.test.ts", "$NODE_ENV"]
outputs = ["dist/"]
```

- Paths are relative to the package; `//` makes them workspace-relative.
- A plain path matches a file or everything in a directory of that name; `dir/` is the same.
- `!pattern` excludes. The task's own outputs are always excluded.
- Files ignored by `.gitignore` are skipped when a glob finds them, but a pattern that names an
  ignored directory (`gen/**`) still sees its files.
- `inputs = []` is valid: the key is then just the command and the dependencies' outputs.
- Declared outputs must exist after a successful run. On a cache hit, missing or modified
  outputs are restored, and files matching the outputs that the cached run didn't produce are
  removed, so the outputs look exactly like that run left them.
- Two tasks shouldn't declare overlapping outputs (`out/` and `out/b.txt`): restoring one
  would remove the other's files.
- Patterns can't point outside the workspace: `..` past the root and absolute paths are errors.
- Only successful runs are cached.

With `depfile`, the command writes a Make-style dep file listing what it read. After that, a
change to an input the dep file doesn't list is a cache hit, while adding or removing an input
file is still a miss. A dep file can narrow the inputs, never extend them.

`giant why <task>` shows what changed; `giant log <task>` prints the last run's output.
