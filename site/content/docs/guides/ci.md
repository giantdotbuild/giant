+++
title = "CI"
description = "Check that every crate and binary has a task, run what a change affects, and share the cache with everyone."
weight = 9
+++

## A pipeline

With the remote cache in `giant.toml` and a write token in your CI secrets, a pipeline is mostly
this:

```console
$ giant init --check
$ giant check
```

`init --check` fails when a crate, binary or script has no task, or when a rule task is broken
because its code moved. `check` is whatever your "everything" task is, say:

```toml,name=giant.toml
[task.check]
description = "Everything CI runs"
deps = ["//...:lint", "//...:test"]
```

CI runners set `CI`, and with it the log gets every task's output as it comes, each line
prefixed with the task's name, and a progress line like `7/16 done · 5 cached · 8 running` after
each task finishes, plus `0/16 done` once giant has worked out what to run. `--no-progress` or
`GIANT_NO_PROGRESS=1` leaves those out.

With a shared cache, set `GIANT_CACHE_COMPILERS=1` and `CARGO_INCREMENTAL=0` in CI too, so go and
sccache reuse compiled packages and crates from earlier runs. See
[Compilers](@/docs/guides/remote-cache.md#compilers).

## Only what changed

On pull requests, `affected` skips what the change doesn't touch:

```console
$ giant affected --since origin/main test lint --run
```

A task is affected when a changed file matches its `inputs`, or for a task without `inputs`, when
the file is in its package. Changing a package's `giant.toml` affects all its tasks, changing a
workspace input affects every cached task, and dependents of affected tasks are affected too. It
uses jj when the repo is a jj repo, git otherwise, and includes uncommitted files.

With a warm remote cache, untouched tasks are cache hits anyway, so `affected` mostly saves the
time it takes to check them.

## GitHub Actions

Something like this. `affected` needs the base revision, hence `fetch-depth: 0`:

```yaml,name=.github/workflows/ci.yml
name: ci
on: [push, pull_request]

jobs:
  check:
    runs-on: ubuntu-latest
    env:
      GIANT_CACHE_TOKEN: ${{ secrets.GIANT_CACHE_TOKEN }}
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - run: cargo install --locked --git https://github.com/giantdotbuild/giant
      - run: giant init --check
      - run: giant check
        if: github.event_name == 'push'
      - run: giant affected --since origin/${{ github.base_ref }} test lint --run
        if: github.event_name == 'pull_request'
```

On a runner with a persistent disk, a daily `giant cache gc --max-size 20G` keeps the local cache
tidy.

## Output for machines

`--events ci-events.jsonl` writes every cache decision and task result as JSON lines, for
dashboards or scripts. The exit code is the first failing task's. See
[the CLI reference](@/docs/reference/cli.md#event-stream).
