+++
title = "Built-in rules"
description = "The rules giant ships with, and the discoverers giant init runs."
weight = 2
+++

## Rules

| Rule | Attributes | What it does |
|---|---|---|
| `cargo_binary` | `crate` (task name), `bin` (crate), `profile` (`release`), `target`, `subcommand` (`build`) | `cargo build -p crate --bin bin`, with `--target target` when set, built in `target/build-<target>/`. `subcommand = "zigbuild"` runs `cargo zigbuild` instead. Inputs: the crate and every local crate it depends on, plus `Cargo.lock`, the workspace's cargo config, and the files and environment variables their `Cargo.toml` lists under `[package.metadata.giant]` as `data` and `env`. Uses cargo's dep file. |
| `cargo_test` | `crate` (task name), `runner` (`cargo`) | `cargo test -p crate --no-fail-fast`, with the same inputs. With `runner = "nextest"`, `cargo nextest run -p crate --no-tests=pass --no-fail-fast`, which skips doctests and runs every test binary in parallel. A failed batch reads the failing tests and build errors from the output instead of rerunning each crate |
| `cargo_clippy` | `crate` (task name) | `cargo clippy -p crate --all-targets --keep-going -- -D warnings`, with the same inputs plus `clippy.toml`. A failed batch reads the failing crates from the output |
| `go_binary` | `package` (`.`), `out` (`bin/<task name>`) | `go build -o out package`. Inputs: the files of every package it imports from your module or from modules `replace`d by a directory in the workspace, plus their `go.mod` and `go.sum`, and `go.work`. Binaries of one module that need building [batch](@/docs/concepts/caching.md#batches) into one `go build`, unless `package` or `out` is set |
| `node_script` | `script` (task name), `outputs` | Runs a `package.json` script with the package manager whose lock file is nearest. Inputs: the package's files, the lock file, shared config like `tsconfig*.json` and eslint or prettier config in the directories above it, and the files of every local package it depends on. It runs after those packages' `build` scripts. |
| `python_tool` | `tool` (default: the task name) | Runs a Python tool, like `pytest` or `ruff check`, with `uv run`, `poetry run` or `pdm run` for the nearest lock file, when the project or its workspace root depends on the tool; otherwise from the PATH. Inputs: the project's files, the lock file and the workspace root's `pyproject.toml`, and the files of every local project it depends on, leaving out bytecode, tool caches and virtualenvs. |
| `gradle_task` | `tasks` (default: the task name) | Runs Gradle tasks with `./gradlew`, or `gradle` without a wrapper, and `--max-workers` set to giant's `-j`. Not cached: Gradle tracks what's up to date. With `compilers = true`, Gradle's build cache uses giant's server. |
| `container_image` | `image` (default: the task name), `dockerfile` (default: `Dockerfile`), `tool`, `push` | Builds an image in the Dockerfile's directory with `tool`, or the first of docker, podman and buildah on the PATH. Not cached on its own. With `push` (a repository), it's cached on the build context minus `.dockerignore`, tagged with `$GIANT_KEY` and pushed, and a fresh machine checks the registry first (skopeo, or `docker manifest inspect`). |
| `meson_build` | none | `meson setup build && meson compile -C build` in the package. With giant's sccache server running, sccache goes in front of the compilers set in the environment |

`profile` takes `release`, `dev` (or `debug`), or the name of a custom cargo profile.

`cargo_binary`, `cargo_test` and `cargo_clippy` run from the cargo workspace root and
[batch](@/docs/concepts/caching.md#batches): when several crates miss the cache at once, one
`cargo test -p a -p b` runs instead of one cargo per crate. Binaries batch with the others of the
same profile, target and subcommand.

```toml,name=crates/api/giant.toml
[task.apid]
rule = "cargo_binary"
crate = "api"
bin = "apid"
profile = "dev"
```

## Discoverers

Run by `giant init`, in this order.

| Name | Looks for | Adds |
|---|---|---|
| `cargo` | `Cargo.toml` | per crate: a `cargo_binary` task per binary, `test` and `lint`. cargo-fuzz crates are skipped |
| `go` | `go.mod` | a `go_binary` task per main package, and `test` (`go test ./...`) per module |
| `node` | `package.json` | a task per script, with npm, pnpm, yarn or bun depending on the lock file. `test`, `lint`, `typecheck` and `check` use `node_script`, and so does `build` when the entry points name a build directory like `dist`, which becomes its output |
| `python` | `pyproject.toml` | per project: `test` (pytest, when it's configured and there are tests), `lint` (ruff) and `typecheck` (pyright, or mypy), all `python_tool`. Members of a uv workspace only get `test`; projects inside another one are fixtures and get nothing |
| `gradle` | `settings.gradle(.kts)`, `build.gradle(.kts)` | per topmost build: `build` (assemble) and `test`, both `gradle_task`. Subprojects and `buildSrc` are part of the build |
| `cmake` | `CMakeLists.txt` | per topmost project: `build` (`cmake -S . -B build && cmake --build build`) and `test` (`ctest -j "$GIANT_JOBS"`) when it enables tests |
| `meson` | `meson.build` | per topmost project: `build` (`meson_build`) and `test` (`meson test`, with every slot) when it declares tests |
| `docker` | `Dockerfile`, `Dockerfile.*`, `*.Dockerfile` | an `image` task using `container_image`, depending on the cargo and Go binaries it copies in |
| `nix` | `flake.nix` | a `nix-<package>` task per package for this system, running `nix build .#<package>`, if `nix` is installed |

Image and Nix tasks aren't cached by giant. Your own discoverers go in `[workspace] discover`, see
[Writing a rule](@/docs/guides/writing-a-rule.md#discoverers).
