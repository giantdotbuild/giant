+++
title = "Go"
description = "A cached build task per main package, inputs worked out by go list."
weight = 2
+++

## Set it up

```console
$ giant init go
added //cmd/api:api
added //cmd/worker:worker
```

Each main package gets a `go_binary` task in its directory, and each module gets `test`
(`go test ./...`). The root keeps `go vet` and `gofmt`.

```toml,name=cmd/api/giant.toml
[task.api]
rule = "go_binary"
```

## What the rule looks at

`go_binary` runs `go list -deps` and uses the Go files of every package in your module that the
binary imports, plus `go.mod` and `go.sum`. Changing a shared package reruns the binaries that
import it and nothing else:

```console
$ giant why //cmd/worker:worker
cmd/worker:worker: will run
  - file internal/greet/greet.go changed
```

The binary goes to `bin/<task name>` in the package (`out` changes it), and is restored from the
cache like any output.

When several binaries of a module need building, they share one
[batch](@/docs/concepts/caching.md#batches): a single `go build` for all of them, so the packages
they share compile once. Each binary still ends up in its own package's `bin/`. A task that sets
`package` or `out` builds on its own.

## go build and -j

`go build` runs its own compilers in parallel and doesn't take part in make's jobserver. If
several Go builds at once overload the machine, set `cpus` on the task so it takes more of the
`-j` slots:

```toml
[task.api]
rule = "go_binary"
cpus = 4
```
