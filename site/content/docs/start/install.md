+++
title = "Install"
description = "giant is a single binary. There are no releases yet, so for now you build it from source."
weight = 1
+++

## With cargo

You need Rust 1.85 or newer:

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

giant is developed and tested on Linux. It should work on macOS too, but I haven't used it there
much yet. Windows isn't supported at the moment.
