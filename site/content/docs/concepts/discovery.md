+++
title = "Discovery"
description = "giant init finds the things in your repo that need tasks, and is safe to rerun whenever the repo changes."
weight = 5
+++

## What init does

`giant init` writes a starter `giant.toml` if there isn't one, then runs discoverers and adds the
tasks they find, creating a `giant.toml` in each package that needs one.

| Discoverer | Adds |
|---|---|
| `cargo` | per crate: a `cargo_binary` task per binary, `test` (with nextest, if `cargo-nextest` is installed) and `lint`. cargo-fuzz crates are skipped |
| `go` | a `go_binary` task per main package, and `test` per module |
| `node` | a task per `package.json` script, run with npm, pnpm, yarn or bun depending on the lock file; builds, tests, lints and type checks are cached. In a workspace, only its members get tasks, so templates and fixtures are left out |
| `python` | per `pyproject.toml` project: `test` with pytest, `lint` with ruff and `typecheck` with pyright or mypy, when the project uses them, cached with `python_tool`. uv workspace members get only their own `test` |
| `gradle` | per Gradle build: `build` (assemble) and `test` with `gradle_task`, which shares Gradle's build cache through giant's server |
| `cmake` | per topmost CMake project: `build`, configuring and building in `build/`, and `test` with ctest when the project enables tests. Projects inside another one are left out, as parts, examples or fixtures |
| `meson` | per topmost Meson project: `build`, set up and compiled in `build/`, and `test` with `meson test` when it declares tests. Subprojects and projects inside another one are left out |
| `docker` | an `image` task per Dockerfile, depending on the binaries it copies in |
| `nix` | a `nix-<package>` task per flake package for this system, if `nix` is installed |

When packages get a `test` or `lint` and the root has none, the root gets one that runs them all
(`//...:test`), so `giant test` tests the whole repo whatever languages it holds.

```console
$ giant init          # run them all
$ giant init go       # just one
$ giant init --check  # in CI: exit 1 if anything is missing
```

For Rust and Go, the starter leaves building and testing to the discoverers, so `//...:test`
doesn't run everything twice.

## Rerunning

Rerun it whenever you add a crate or a binary. It only adds tasks that aren't there yet, keeps
your edits and comments, and never removes anything. When a binary goes away, init warns that its
task is broken, and `--check` fails, so you can delete it.

If you delete a generated task on purpose, list it so init doesn't add it back:

```toml,name=crates/api/giant.toml
ignore_discovered = ["lint"]    # or ["*"] for the whole package

[task.test]
rule = "cargo_test"
crate = "api"
```

It's a top-level key, so it goes above the first table.

## Images and flakes aren't cached

Image and Nix tasks always run. An image lives in the Docker daemon, not in a file giant could
restore, and Docker's layer cache already skips unchanged steps. Nix has its own store. What
giant adds is ordering: a Dockerfile with `COPY target/release/api /usr/bin/` makes the image
task depend on the `api` binary task, so it builds first.

To skip an image that's already in a registry, add an
[`exists` check](@/docs/concepts/caching.md#results-kept-elsewhere).

## Your own discoverers

For what giant doesn't know about (Helm charts, Terraform modules), a discoverer is a Starlark
function. See [Writing a rule](@/docs/guides/writing-a-rule.md#discoverers).

Bazel has Gazelle as a separate tool for this, and Pants has `pants tailor`, which is where the
idea came from.
