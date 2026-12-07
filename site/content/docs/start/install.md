+++
title = "Install"
description = "giant is a single binary. Download a release, or build it with cargo or Nix."
weight = 1
+++

## Download a release

Each [release](https://github.com/giantdotbuild/giant/releases) has binaries for Linux and
macOS. On Linux x86_64:

```console
$ curl -fsSL https://github.com/giantdotbuild/giant/releases/latest/download/giant-x86_64-unknown-linux-musl.tar.gz | tar xz
$ sudo mv giant /usr/local/bin/
```

For other machines, swap the name in the URL:

| Machine | File |
|---|---|
| Linux, x86_64 | `giant-x86_64-unknown-linux-musl.tar.gz` |
| Linux, ARM | `giant-aarch64-unknown-linux-musl.tar.gz` |
| macOS, Apple silicon | `giant-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `giant-x86_64-apple-darwin.tar.gz` |

The Linux binaries are static, so they run on any distribution, NixOS and Alpine included. The
macOS ones need macOS 11 or newer. Each file has a `.sha256` next to it.

## With cargo

You need Rust 1.89 or newer:

```console
$ cargo install --locked --git https://github.com/giantdotbuild/giant
```

Or from a clone, `cargo install --path . --locked`.

## With Nix

There's a flake, which builds giant and runs its tests:

```console
$ nix profile install github:giantdotbuild/giant
$ nix run github:giantdotbuild/giant -- --help
```

## Shell completion

Set this up early. It completes task names with their descriptions, which is the quickest way to
find your way around a repo you don't know yet:

```console
$ giant completions zsh > ~/.zfunc/_giant
```

There's bash, fish and nu too, see [the CLI reference](@/docs/reference/cli.md#completions).

## Platforms

giant is developed on Linux, and CI runs the tests on Linux and macOS. I haven't used it much on
macOS myself yet. Windows isn't supported at the moment.
