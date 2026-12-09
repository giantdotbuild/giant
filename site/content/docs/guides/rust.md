+++
title = "Rust workspaces"
description = "Per-crate build, test and clippy tasks that only rerun when that crate or one of its local dependencies changes."
weight = 1
+++

## Set it up

```console
$ giant init cargo
```

That adds, in each crate's directory, a task per binary (`cargo_binary`), `test` (`cargo_test`)
and `lint` (`cargo_clippy`). The root gets `test` and `lint` that run every crate's, plus `fmt`, and
`[workspace] inputs` gets `rust-toolchain.toml` and any other toolchain pins at the root.

```toml,name=crates/api/giant.toml
[task.api]
rule = "cargo_binary"

[task.lint]
rule = "cargo_clippy"
crate = "api"

[task.test]
rule = "cargo_test"
crate = "api"
```

## What the rules look at

The inputs of each task are the crate's directory and those of every local crate it depends on,
from `cargo metadata`, plus `Cargo.lock`, the workspace's `Cargo.toml`, `.cargo/config.toml` and
`rust-toolchain.toml`. `cargo_binary` also reads cargo's dep file, so an edit to a `.rs` file the
binary doesn't compile is still a hit. `cargo_clippy` adds `clippy.toml`. Nested `target/`
directories (say, a guest crate that `build.rs` builds) are left out. `cargo_binary` needs the
target directory inside the workspace, so it can cache what's built there.

They also key on the environment cargo, rustc and the C compilers of build scripts read:
`RUSTFLAGS`, `RUSTDOCFLAGS` and their `CARGO_ENCODED_` forms, `CARGO_BUILD_*`, `CARGO_PROFILE_*`,
`CARGO_TARGET_*`, `CC`, `CXX`, `AR` and their `_<target>` forms, `CFLAGS*`, `CXXFLAGS*` and
`PKG_CONFIG*`. `RUSTC_WRAPPER` doesn't count, so a machine using sccache shares results with one
that doesn't.

A crate that reads files outside its directory, like an `include_str!` of a shared file or a test
that opens a fixture elsewhere, lists them in its `Cargo.toml`. Paths are relative to the crate, or
to the workspace root with `//`, and the crates that depend on it get them too:

```toml,name=Cargo.toml
[package.metadata.giant]
data = ["//sdks/python"]
env = ["APP_VERSION"]
```

`env` lists the environment variables a crate bakes in with `env!` or `option_env!`, so a build with
a different value doesn't come from the cache.

`cargo_binary` builds with `--release` by default; `profile = "dev"` changes that. For another
platform, set `target`, and `subcommand = "zigbuild"` to link with cargo-zigbuild:

```toml,name=crates/cli/giant.toml
[task.cli-linux-arm]
rule = "cargo_binary"
crate = "cli"
target = "aarch64-unknown-linux-musl"
subcommand = "zigbuild"
```

A build for another target goes in a target directory of its own, `target/build-<target>/`, so
the binary ends up in `target/build-<target>/<target>/release/`. Builds for different targets then
run side by side; in one target directory, cargo has them take turns.

Each zigbuild command gets its own `CARGO_ZIGBUILD_CACHE_DIR`, since cargo-zigbuild fails when
builds running side by side share one.

## Running

```console
$ giant //...:test      # every crate's tests
$ giant //...:lint
$ giant //crates/api:api
```

Edit one crate and the next `//...:test` reruns that crate and the crates that depend on it. The
rest are up to date.

## Where it helps, and where it doesn't

giant leaves compiling to cargo. It decides whether to run `cargo test -p crate` at all. So the
win is in the runs where most crates didn't change: those are skipped entirely, tests included,
where `cargo test --workspace` would compile-check everything and run every test again.

When a crate that everything depends on changes, most tasks rerun. The crates that rerun share one
[batch](@/docs/concepts/caching.md#batches), `cargo test -p a -p b ...`, so cargo builds and tests
them in one go instead of each waiting for the lock on `target/`. Expect that to take about as
long as `cargo test --workspace`. When the batch fails, giant reads the failing crates from the
output, and the rest pass without running again.

Each run resolves features for the crates it selects. A run that tests one crate can build a
shared dependency with fewer features than a run that tests many, so switching between the two
rebuilds that dependency. If that gets slow, a
[workspace-hack crate](https://docs.rs/cargo-hakari) gives every selection the same features.

## Formatting

`cargo fmt` is fast and touches every crate, so it stays a plain root task. For CI, a cached
check is cheap to add:

```toml,name=giant.toml
[task.fmt-check]
run = "cargo fmt --check"
inputs = ["**/*.rs", "rustfmt.toml"]
```
