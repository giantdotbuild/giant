+++
title = "CLI"
description = "Every command and flag. giant with no arguments lists tasks, and giant <task> runs one."
weight = 4
+++

## Overview

```text
giant                          list tasks in this package (and the root)
giant <task> [args] [task...]  run tasks
giant run <task> [args]        run tasks, when a name clashes with a command
giant list [--all]             list tasks; --all for every package
giant //pkg                    list the tasks in that package
giant watch <task> [args]      run, then rerun whenever the task's files change
giant why <task>               explain whether a task would run, and why
giant log <task>               output of a task's last run
giant query <expr>             deps(x), rdeps(x) or a pattern, one label per line
giant graph [tasks] [--format tree|dot|mermaid]
giant affected [names] [--since main] [--run]
giant cache stats|dir|clean
giant cache gc [--max-size 10G] [--max-age 30d] [--dir DIR]
giant cache serve [--addr 127.0.0.1:7878] [--dir DIR] [--token T] [--read-token R]
giant init [names] [--check]
giant completions <shell>
```

## Running tasks

`giant <task> --help` shows what a task is for: its full description, its arguments, what it runs,
its deps and whether it's cached. `giant <task> -- --help` passes `--help` to the command instead.

`giant <task> [args]` runs a task, with its dependencies first. Several tasks run in the order
given: `giant fmt test`. A task with `args` takes its arguments from the words after it; one
without takes the rest of the line, unless the next word is another task. `--` forces the rest to
be arguments.

Your task wins when its name matches a built-in command. `giant --builtin log build` reaches the
built-in, and `giant list` points it out when a task shadows a command.

While several tasks run, a live status shows each one with its latest output line, and only
failing tasks print their output. Off a terminal (scripts, agents) you get a line per task plus
the end of each failing task's output, so logs stay short; `giant log <task>` has the rest.
`--stream` or `-v` prints everything as it comes instead, and so does a run with `CI` set, as CI
runners do, even on a terminal. A lone task, or one marked `interactive`, gets the terminal.

## Global flags

| Flag | |
|---|---|
| `-j, --jobs N` | Parallelism (default: CPUs, or `[workspace] jobs`). Shared with the tools tasks run, through a jobserver |
| `-f, --force` | Ignore cache hits |
| `--verify` | Run cache hits anyway; fail tasks whose outputs differ from the cache |
| `-k, --keep-going` | After a failure, keep running tasks that don't depend on it |
| `-n, --dry-run` | Print the tasks and their commands, and whether each is a cache hit or will run |
| `-y, --yes` | Answer yes to `confirm` questions |
| `-q, --quiet` | Only print errors |
| `-v, --verbose` | Also print commands and cache decisions |
| `--stream` | Print every task's output as it comes, instead of the live status |
| `--no-progress` | No progress line after each task in streamed output. Also `GIANT_NO_PROGRESS=1` |
| `-C, --directory DIR` | Run as if started in `DIR` |
| `--events SINK` | Write the event stream as JSON lines to `-` (stdout; task output then goes to stderr) or a file |
| `--builtin` | Use the built-in command even if a task has the same name |

## list

Lists tasks with their descriptions. Without one, it shows the task's rule, its command, or `→`
and its deps. `◆` marks cached tasks. `--all` lists every package. Piped, it leaves out the hint
line, so this picks a task with fzf:

```console
$ giant $(giant list | fzf | awk '{print $1}')
```

## why and log

`giant why <task>` says whether a task would run, and what changed since its last run. It also
covers the task's dependencies. `giant log <task>` prints the output of the last run, failed
or not, or of the cached run after a cache hit, each command after a `$`. A lone task without
`inputs` gets the terminal, so there's nothing to keep for it.

## watch

Runs the tasks, then again whenever a file they read changes: their `inputs`, or for tasks
without inputs, their package directory.

## query and graph

```console
$ giant query "deps(//svc/api:build)"     # what it needs
$ giant query "rdeps(//libs/auth:build)"  # what needs it
$ giant query "//svc/..."                 # a pattern
$ giant graph //svc/api:build --format dot
```

`graph` prints a tree by default, or Graphviz `dot` or Mermaid.

## affected

Lists tasks touched by changes between `--since` (default `main`) and the working copy, including
uncommitted and untracked files. Names filter the result, and `--run` runs them:

```console
$ giant affected --since origin/main test --run
```

See [CI](@/docs/guides/ci.md#only-what-changed) for what counts as affected.

## cache

| Command | |
|---|---|
| `giant cache stats` | Entry counts and size |
| `giant cache dir` | Print the cache directory |
| `giant cache clean` | Delete the local cache |
| `giant cache gc` | Evict entries unused for `--max-age` (`30d`), then the least recently used until it fits `--max-size`. `--dir` trims another directory, like a cache server's, and works outside a workspace |
| `giant cache serve` | Serve the cache over HTTP: `--addr`, `--dir`, `--token` (read and write), `--read-token` |

`gc` keeps file contents written in the last hour, so it's fine to run while builds are going.

## init

```console
$ giant init            # every discoverer
$ giant init go         # just one
$ giant init --check    # report what's missing or broken, exit 1 if anything is
```

See [Discovery](@/docs/concepts/discovery.md).

## completions

Completes built-in commands and the tasks of the package you're in, with descriptions:

```console
$ giant completions bash > ~/.local/share/bash-completion/completions/giant
$ giant completions zsh > ~/.zfunc/_giant
$ giant completions fish > ~/.config/fish/completions/giant.fish
$ giant completions nu | save -f ~/.config/nushell/giant.nu
```

For zsh, put `fpath+=(~/.zfunc)` before `compinit`. For nu, add `use giant.nu *` to `config.nu`.

## Parallelism

`-j N` is shared by giant and the tools it runs. Tasks get a GNU make jobserver in `MAKEFLAGS` and
`CARGO_MAKEFLAGS`, so `make`, `ninja`, `cargo` and the compilers they start take slots from the
same pool: `giant -j 8` with three cargo builds runs at most eight compilers in total. A tool given
its own `-j` ignores the pool, except ctest, which treats it as an upper limit. Tasks get the
run's `-j` in `$GIANT_JOBS` for that. For tools without jobserver support, set `cpus` on the task.

On Linux, the jobserver is passed as a named pipe, which ninja needs. If the `make` on your `PATH`
is a GNU make older than 4.4, which stops on a named pipe, it's passed as two file descriptors
instead, as it always is on macOS, and ninja runs with its own `-j`.

## Colors

giant colors its output on a terminal, or with `CLICOLOR_FORCE` set, and never with `NO_COLOR`.
Tasks print through giant, so the tools they run see a pipe. When giant colors, it tells them to
color too, with `CLICOLOR_FORCE=1`, `FORCE_COLOR=1` and `CARGO_TERM_COLOR=always`, unless you set
those yourself. When it doesn't, it strips color codes from what tasks print, and `giant log` does
the same. A task that redirects a tool's output to a file can get color codes in it: set
`NO_COLOR` or the tool's own setting in the task's `env`.

## Exit codes and Ctrl-C

`0` on success. A failing task's exit code is passed through (the first one, if several fail).
`2` for usage and configuration errors, and `130` after Ctrl-C.

The first Ctrl-C stops new tasks from starting and interrupts running ones, including their
child processes. A second one kills them and exits.

## Event stream

`--events -` (or `[workspace.events] sinks`) writes one JSON object per line:

```json
{"ts":1765065600123,"event":"cache_miss","task":"//:build","key":"9f2c…","reasons":["file src/main.rs changed"]}
```

Events: `build_started`, `task_started`, `cache_hit`, `cache_miss`, `batched`, `command`, `output`,
`task_finished` (with `status`: `ok`, `cached`, `fresh`, `exists`, `failed` or `skipped`) and
`build_finished`. Every event has `ts`, milliseconds since the Unix epoch. A `batched` event lists
the `tasks` of a [batch](@/docs/concepts/caching.md#batches) and its `lead`, whose name the
batch's `command` and `output` events carry. A batchable task that runs alone, such as a rerun
after a failed batch, gets a `batched` event listing only itself.
