+++
title = "Workspace layout"
description = "Every directory with a giant.toml is a package. The root one has a [workspace] table."
weight = 3
+++

## Packages

A typical layout looks something like this:

```text
shop/
  giant.toml              [workspace], repo-wide tasks (fmt, lint, check)
  crates/api/giant.toml   the api binary and its tests
  crates/core/giant.toml
  services/web/giant.toml
  deploy/giant.toml       tasks that depend on the others
```

I'd put a `giant.toml` next to each thing you build (a crate, a Go command, an app) rather than
one big file at the root. It keeps tasks close to the code, and it makes
[affected](@/docs/guides/ci.md) more precise. `giant init` does it that way too.

Scripts run in their package's directory, so `run = "cargo test"` in `crates/api` runs there.

## Finding the root

giant walks up from the current directory. The root is the nearest `giant.toml` with a
`[workspace]` table, or else the outermost `giant.toml`. The search stops at a repository root, a
directory containing `.git` or `.jj`.

## Names resolve where you stand

A bare task name resolves in the package you're in, then in the root. So `giant fmt` works from
anywhere when `fmt` lives in the root, and `giant test` inside `crates/api` runs that crate's
tests. To reach a task elsewhere, use its [label](@/docs/concepts/labels.md):
`giant //crates/api:test`.

## What giant keeps on disk

| Where | What |
|---|---|
| `~/.cache/giant` | The cache, shared by every checkout on the machine |
| `.giant/` in the root | The last run of each task, memoized rule results and a stat cache |

Both are safe to delete; things just rerun. `giant init` adds `.giant/` to `.gitignore`.
