+++
title = "Sharing a cache"
description = "Run a small HTTP cache server, let CI fill it, and everyone else gets cache hits."
weight = 4
+++

## The server

giant ships with one:

```console
$ giant cache serve --addr 0.0.0.0:7878 --dir /var/cache/giant \
    --token "$CI_TOKEN" --read-token "$DEV_TOKEN"
```

Then point the workspace at it:

```toml,name=giant.toml
[workspace.cache]
remote = "http://cache.internal:7878"
```

Clients send `GIANT_CACHE_TOKEN` as a bearer token. `--token` allows reading and writing, and
`--read-token` only reading, so a common setup is the write token in CI and the read token on
laptops. Without `--token`, anyone who can reach the server can read and write.

## S3 instead of a server

Point the workspace at a bucket and there's no server to run:

```toml,name=giant.toml
[workspace.cache]
remote = "s3://my-build-cache/giant"
```

giant uses the usual `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`, plus
`AWS_REGION`. For other S3-compatible stores, like R2, Garage or Ceph, set `AWS_ENDPOINT_URL` too.
Access control is IAM: a policy that can write for CI, and a read-only one for laptops with
`upload = false`. S3 doesn't record reads, so evict by age with a lifecycle rule (say 30 days)
instead of `giant cache gc`.

## The protocol

It's plain HTTP: `GET` and `PUT` of `ac/<key>` for task results and `cas/<hash>` for file
contents. Any server that handles that works too, like nginx with WebDAV, and in a bucket the
objects use the same paths. It isn't Bazel's remote cache protocol, so a Bazel cache server
won't work as is.

## How clients behave

- giant checks the local cache first, then the remote, and keeps what it downloads.
- Successful runs are uploaded, unless `upload = false` in `[workspace.cache]` or
  `GIANT_CACHE_UPLOAD=0`. With a read-only token, set one of those, or every upload gets refused
  with a warning.
- If the remote can't be reached, giant warns once and carries on with the local cache.
- `GIANT_REMOTE_CACHE` overrides the URL, and an empty value turns the remote off for a run.

## Trust

The server checks that uploaded file contents match their hash. It can't check that a task result
is honest, so anyone with the write token can put bad results in the cache. Keep that token in CI,
and keep the server off the public internet.

## Housekeeping

The built-in server stores plain files and doesn't evict anything on its own. Trim it daily:

```console
$ giant cache gc --dir /var/cache/giant --max-size 100G
```

That works outside a workspace. The server records when entries were last read, so `gc` drops the
least recently used first. The local cache on your machine is trimmed the same way, without
`--dir`.

## Compilers

giant can also be the cache for go and for [sccache](https://github.com/mozilla/sccache), so
compiled Go packages and Rust crates are shared through the same server and token as task
results. Turn it on in CI:

```console
$ GIANT_CACHE_COMPILERS=1 giant check
```

or for everyone with `compilers = true` in `[workspace.cache]`. Tasks then get:

- `GOCACHEPROG`, which makes giant go's build cache. A fresh machine downloads the packages CI
  already compiled instead of compiling them.
- If `sccache` is on the PATH: `RUSTC_WRAPPER=sccache` with sccache's WebDAV backend pointed at
  the server, and `CARGO_INCREMENTAL=0`, since sccache doesn't cache incremental builds.

Anything you've set yourself, like your own `RUSTC_WRAPPER`, wins. None of it counts toward task
keys, so machines with and without it share task results.

The Rust side suits CI better than laptops. Incremental builds are faster for the edit loop, and
switching `CARGO_INCREMENTAL` makes cargo rebuild a target directory it built the other way.
sccache also skips binaries, proc-macros and build scripts, and hits need the same checkout path
on every machine, which CI runners usually have. `giant cache gc --dir` trims sccache's entries
along with the rest.

Outside giant, the same works by hand: `GOCACHEPROG="giant cache gocacheprog"` for go, and
`SCCACHE_WEBDAV_ENDPOINT=<server>/sccache` with `SCCACHE_WEBDAV_TOKEN` for sccache.

## Machines missing each other's hits

The key includes environment set in config, so an absolute path in `env` (like `$HOME/...`) makes
keys differ between machines. Keep env values relative where you can, and check with
`giant why <task>` on both.
