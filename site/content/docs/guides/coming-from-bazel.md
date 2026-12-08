+++
title = "Coming from Bazel or Buck2"
description = "The labels and Starlark will look familiar. The grain is coarser, and there's no sandbox."
weight = 11
+++

## What's familiar

Labels (`//libs/auth:build`, `//...:test`), packages as directories with a build file, and rules
written in Starlark that `load()` each other. `giant query "deps(...)"` and `"rdeps(...)"` work
on tasks.

## What's different

Bazel and Buck2 build the graph out of single tool invocations, run each in a sandbox, and can
execute remotely. That makes them hermetic: a cache hit is correct because an action can't read
anything it didn't declare.

giant works at the level of a task, one `cargo build` or `go build`, and doesn't sandbox. A task
that reads an undeclared file can get a stale cache hit. The built-in rules reduce that risk by
asking cargo and go which files matter, but nothing enforces it. In return there's no toolchain
to port: your tasks run cargo, go and npm as they are.

| | giant | Bazel / Buck2 |
|---|---|---|
| Unit of work | a task (a command) | an action (one tool invocation) |
| Sandboxing | none | yes |
| Remote execution | no | yes |
| Remote cache | HTTP `GET`/`PUT`, its own layout | REAPI or HTTP |
| Config | TOML, Starlark for rules | Starlark everywhere |
| Language support | your existing tools | rules that drive compilers directly |
| Build file generation | `giant init`, built in | Gazelle (Bazel), none in Buck2 |

## Which one

If the repo is huge, the build matrix is wide, or correctness across hundreds of engineers matters
more than setup time, use Bazel or Buck2. They're really good at that. giant is for repos of a
handful of services, where five-minute onboarding and fast no-op runs matter more.
