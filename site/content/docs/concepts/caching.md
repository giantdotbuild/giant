+++
title = "Caching"
description = "Give a task inputs and it's cached: it only runs when what it reads changes, and its outputs come back from the cache otherwise."
weight = 3
+++

## Inputs make a task cached

So far this is a task runner. The interesting bit is `inputs`:

```toml,name=giant.toml
[task.proto]
run = "buf generate"
inputs = ["proto/**/*.proto", "buf.gen.yaml"]
outputs = ["gen/"]
```

Now giant hashes the files matching `inputs` together with the command. If nothing changed since
a successful run, the task doesn't run, and if `gen/` was deleted or edited it's restored:

```console
$ giant proto
✓ proto 412ms (no previous run)
$ giant proto
≡ proto up to date
$ rm -rf gen && giant proto
≡ proto cached
```

A task without `inputs` always runs, like a just recipe. That's on purpose: caching is something
you opt into per task.

## What goes into the key

- the command, shell, arguments and working directory
- the environment set in config (values are hashed)
- the content of every file matching `inputs`
- the value of each `$VAR` listed in `inputs`, where `$PREFIX*` stands for every variable whose
  name starts with `PREFIX`
- the tools listed in `tools`
- the outputs of each cached dependency
- the workspace inputs (below)

Dependencies that rerun but produce the same outputs don't invalidate what comes after them.

## Tools

`tools` lists the programs a task runs, each a name or a name and arguments:

```toml,name=giant.toml
[task.docs]
run = "mdbook build"
inputs = ["book.toml", "src"]
outputs = ["book"]
tools = ["mdbook", "dot -V"]
```

giant finds each on the PATH. A tool in the nix store counts by its store path. Any other tool
counts by what it prints when run with the arguments, `--version` without any, worked out once
per run. Upgrading a tool reruns the tasks that list it, and nothing else. The built-in rules list
theirs: cargo and rustc for the cargo rules (and cargo-nextest, clippy-driver or cargo-zigbuild
and zig, as the subcommand needs), go for `go_binary`, the package manager and node for
`node_script`, and the tool for `python_tool`.

## Patterns

Paths are relative to the package, and `//` makes them workspace-relative. A plain path matches a
file or everything in a directory of that name. `!pattern` excludes, and a task's own outputs are
always excluded. Files ignored by `.gitignore` are skipped when a glob finds them.

Arguments work in patterns too. `outputs = ["target/{{profile}}/app"]` keeps each profile's
output in its own place, and each is cached separately.

## Restoring outputs

Declared outputs must exist after a successful run. On a cache hit, missing or modified outputs
are restored, and files under the outputs that the cached run didn't produce are removed, so it
looks the way that run left it. Two tasks shouldn't declare overlapping outputs, since restoring
one would remove the other's files. Symlinks are kept as links, in inputs and outputs, and count
by where they point.

On a miss, giant stores whatever is under the outputs after the run, including files an earlier
run left there. If a task can stop producing a file, have it clear its output directory first.

Only successful runs are cached.

## Workspace inputs

Some files matter to every task, like the lock file that pins your toolchain. List them once:

```toml,name=giant.toml
[workspace]
inputs = ["rust-toolchain.toml", "$RUSTFLAGS"]
```

Changing them then invalidates everything. `giant init` adds the files at the root that pin
toolchains: `rust-toolchain(.toml)`, `.tool-versions`, `(.)mise.toml`, `.nvmrc`, `.node-version`,
`.python-version` and `.go-version`. A package's own `.nvmrc` is already an input of its
`node_script` tasks, and Go's `toolchain` line is in `go.mod`, which `go_binary` reads.

## Dep files

With `depfile`, the command writes a Make-style dep file listing what it actually read. After
that, a change to an input the dep file doesn't mention is still a cache hit. Adding or removing
an input file is always a miss. A dep file narrows the inputs and never extends them. The cargo
rules use cargo's own dep files this way.

## Results kept elsewhere

Some results don't live in files: an image pushed to a registry, a package published somewhere.
For those, `exists` is a command that succeeds when the result is already there. On a cache miss,
giant runs it first, and if it succeeds the task counts as done without running.

```toml,name=giant.toml
[task.image]
run = "docker build -t reg.example.com/api:$GIANT_KEY . && docker push reg.example.com/api:$GIANT_KEY"
exists = "docker manifest inspect reg.example.com/api:$GIANT_KEY"
inputs = ["src/**", "Dockerfile"]
```

The check has to look for something that changes with the inputs. With a fixed tag like `latest`,
the task would never run again. `$GIANT_KEY`, the task's cache key, is the easy way: it's set
for the check and for `run`, and it's the same on every machine for the same inputs. The check's
output is discarded, and `-f` skips it.

## Batches

Some tools are much faster run once over several packages than once per package: a shared build
directory, one startup, one compile of what the packages share. With `batch`, tasks that miss the
cache at the same time run as one command, and each task is still cached on its own:

```toml,name=svc/api/giant.toml
[task.test]
run = "go test ./svc/api/..."
dir = "//"
inputs = ["**/*.go"]
batch = { group = "go-test", run = ["go", "test"], each = ["./svc/api/..."] }
```

If `svc/api` and `svc/auth` both miss, giant runs `go test ./svc/api/... ./svc/auth/...` once. If
only one misses, it runs that task's own `run`. A batch takes the tasks whose cache check is done
when it starts; it doesn't wait for more.

Tasks batch together when they have the same `group`, `run`, directory and environment. The batch
runs in the first task's directory without `$GIANT_KEY`, and `giant log` shows its output for each
of them. When the batch fails, giant reruns each task alone, in parallel up to `-j`, to find out
which ones failed, and caches the ones that pass.

Rerunning repeats work the batch already did. When the tool's output says which tasks failed,
`failed` lets giant read it instead. `pattern` matches the line a failure prints and captures the
task's `id` (with several groups, the first that matched), and `exit` lists the exit codes that
mean tests failed rather than the build:

```toml,name=svc/api/giant.toml
[task.test]
run = "go test ./svc/api/..."
dir = "//"
inputs = ["**/*.go"]

[task.test.batch]
group = "go-test"
run = ["go", "test"]
each = ["./svc/api/..."]
id = "example.com/shop/svc/api"
failed = { pattern = '^FAIL\s+(\S+)', exit = [1] }
```

The tasks the output names fail, and the rest pass and are cached without running again. If the
exit code isn't listed, the rest may not have run, so they run again together as a batch. When
the exit code can't tell, a `stopped` pattern can: a line it matches, such as a build error, means
the tool stopped early. If the output names nothing or a task that isn't in the batch, giant falls
back to rerunning each task alone. The tool should keep going after a failure (`go test` does; for
others it's a flag like `--no-fail-fast`), or the tasks after it never ran.

A task's result counts as the same whether it ran alone or in a batch, so the tool has to give the
same answer either way. With cargo that's nearly true: crates built together can enable more
features of a shared dependency than one crate alone.

## The catch

There's no sandbox. The cache is only as good as `inputs`, so a task that reads a file it doesn't
declare can get a stale hit. When unsure, declare a whole directory, or use a
[rule](@/docs/concepts/rules.md) that asks the tool what it reads.

`giant why <task>` tells you what would make a task run, and `giant log <task>` shows the last
run's output, even after a cache hit.

To catch a missing input, run with `--verify`, say in a nightly CI job. Tasks that would be cache
hits run anyway, and a task whose outputs differ from what the cache has fails, naming the files:

```console
$ giant --verify //...
✗ gen outputs differ from the cached result: out
```

A difference means the task read something its key doesn't cover, or its output isn't
deterministic, like a timestamp in a file. The fresh result replaces the cached one either way.

Some tasks depend on things no file captures: integration tests against a live service, or tests
that are flaky. A cached pass hides them until their inputs change, so turn caching off for those:

```toml,name=giant.toml
[task.test]
rule = "cargo_test"
crate = "store-e2e"
cache = false
```

`giant -f test` also runs everything once without the cache, say in a nightly CI job.

## Where the cache lives

Locally in `~/.cache/giant` (or `$GIANT_CACHE_DIR`), shared by every checkout on the machine. To
share it with CI and colleagues, see [Sharing a cache](@/docs/guides/remote-cache.md).
