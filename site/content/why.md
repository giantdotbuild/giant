+++
title = "Why giant"
description = "Because I kept outgrowing justfiles, and the next step up asked for more than it gave back."
template = "prose.html"
+++

## What it's for

giant started out as a replacement for the justfile I kept copying between projects. A command
runner is great until the repo grows a few services. Then `just test` runs everything every time,
CI takes ages, and the "only rebuild what changed" logic ends up as shell scripts comparing git
diffs.

The usual answer is Bazel or Buck2. They're really good at what they do, but they ask a lot before
they give anything back: BUILD files everywhere, rules that reimplement your toolchain, and a fair
bit of time before `cargo build` works the way it did yesterday. For a monorepo of a few services
and a few gigabytes, that felt like more than it needs.

So giant tries to sit in between. Day one it's a task runner, about as easy to pick up as just.
When a task gets slow, you tell giant what it reads and writes, and from then on it only reruns
when those files change.

## What it cares about

Getting started should take minutes. `giant init` finds your crates, Go binaries, npm scripts,
Dockerfiles and flakes, or wraps an existing justfile or Makefile, so you can run tasks before
reading any of this.

It should be fast when nothing changed. Listing tasks takes a couple of milliseconds, and a run
where everything is up to date mostly costs the time it takes to hash what changed.

It uses your tools as they are. A Rust task runs `cargo build`, a Go task runs `go build`. giant
decides whether to run them at all and leaves incremental compilation to them.

Caching is something you add per task. A task without `inputs` behaves like a just recipe. Add
`inputs` and `outputs` and it's cached and restorable. Use a rule and the inputs are worked out
for you.

## Who it's for

Small and medium-sized monorepos: a handful of services, a few languages, a team that would rather
not maintain a build system on the side. It's built for my own use first (Rust, Go, Docker images
and a lot of Nix), so those get the most attention.

If the repo is huge, or you need hermetic builds and remote execution, Bazel or Buck2 are the
right tools, and [Coming from Bazel](@/docs/guides/coming-from-bazel.md) has the details. If all
you want is a list of commands with arguments, just is probably the better fit.

## What it doesn't do (yet, anyway)

- There's no sandbox. Declared inputs are trusted.
- There's remote caching but no remote execution.
- It's mostly tested on Linux.
- It's early days, so the config format and cache layout may still change.

## Credit

[just](https://github.com/casey/just) for the argument syntax, Bazel and Buck2 for labels and
Starlark, Pants for the idea behind `giant init`, and GNU make for the jobserver. I appreciate all
feedback. If something's off, [open an issue](https://github.com/giantdotbuild/giant/issues).
Thanks!
