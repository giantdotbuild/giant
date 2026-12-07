+++
title = "Rules"
description = "A rule works out a task's command, inputs and outputs for you, usually by asking the project's own tools."
weight = 4
+++

## Why rules

Writing input lists for a Rust crate by hand is tedious and easy to get wrong: a local crate it
depends on changes, and the cache doesn't notice. A rule asks cargo instead:

```toml,name=crates/api/giant.toml
[task.build]
rule = "cargo_binary"
crate = "api"
```

`cargo_binary` runs `cargo metadata` to find the crate and every local crate it depends on, uses
those as inputs, and reads cargo's own dep file. `go_binary` does the same with `go list`.

## Fields

Anything other than the standard task fields goes to the rule (`crate` above). Fields you set
yourself (`run`, `inputs`, `outputs`, `depfile`, `dir`, `description`) override what the rule
returns, and `deps` and `env` are combined. So you can always take over a piece of a rule's
result without rewriting it.

## Built in, or your own

There are rules for cargo binaries, tests and clippy, and Go binaries. See
[Built-in rules](@/docs/reference/rules.md). Your own are Starlark functions:

```toml
[task.site]
rule = "//rules/site.star:site"
theme = "even"
```

[Writing a rule](@/docs/guides/writing-a-rule.md) walks through one.

## Rules are cached too

Rules only touch the world through `ctx` (reading files, globbing, running commands), and every
call is recorded with what it saw. Next time, if none of that changed, giant uses the stored
result without running any Starlark. Commands a rule runs, like `cargo metadata`, are cached on
the command and its declared inputs, so they only rerun when a `Cargo.toml` changes.

## Starlark

[Starlark](https://github.com/bazelbuild/starlark/blob/master/spec.md) is a small, deterministic
dialect of Python, the one Bazel and Buck2 use. If you can read Python you can read a rule.
giant uses the [starlark-rust](https://github.com/facebook/starlark-rust) implementation, thanks
to the Buck2 folks.
