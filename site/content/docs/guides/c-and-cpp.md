+++
title = "C and C++"
description = "Build and test tasks for CMake and Meson projects, with compiles shared through sccache."
weight = 6
+++

## Set it up

```console
$ giant init cmake meson
added //:build
added //:test
added //tools/codegen:build
```

Each topmost CMake or Meson project gets `build`, which configures in `build/` and compiles, and
`test` if it declares tests (`enable_testing()` or `include(CTest)` for CMake, `test()` for Meson).
Projects inside another one, like Meson subprojects, examples and test fixtures, are part of the
outer project and get no tasks of their own.

```toml,name=giant.toml
[task.build]
description = "Configure and build in build/"
run = "cmake -S . -B build && cmake --build build"

[task.test]
description = "Run the tests with ctest"
deps = ["build"]
run = 'ctest --test-dir build --output-on-failure -j "$GIANT_JOBS"'
```

For Meson, `build` uses the `meson_build` rule and `test` runs `meson test`.

## Caching

These tasks always run: CMake, Meson and ninja already know which files to recompile. What giant
adds is sharing the compiles. With `compilers = true` in `[workspace.cache]` and `sccache`
installed, every compile goes through giant's sccache server, which checks the local disk and then
the remote. A fresh checkout or a CI runner gets the objects someone else already compiled:

| fmt, configure and build from scratch | Time |
|---|---|
| Without giant | 22.1s |
| With giant, objects on the remote | 1.5s |

CMake picks up sccache through `CMAKE_C_COMPILER_LAUNCHER` and `CMAKE_CXX_COMPILER_LAUNCHER`,
which giant sets. `meson_build` puts sccache in front of the compilers in `CC`, `CXX`,
`CC_FOR_BUILD` and `CXX_FOR_BUILD`. Both happen when the build directory is configured, so an
existing `build/` keeps what it had; delete it once to switch. See
[Compilers](@/docs/guides/remote-cache.md#compilers) for the server and its settings.

## Parallelism

make, and ninja on Linux, take slots from giant's jobserver, so `giant -j 8` runs at most eight
compilers across every task. ctest reads the jobserver too and gets giant's `-j` as its upper limit.
`meson test` doesn't read it, so its task takes every slot with `cpus = "all"` and runs alone.
