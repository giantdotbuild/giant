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

## The protocol

It's plain HTTP: `GET` and `PUT` of `ac/<key>` for task results and `cas/<hash>` for file
contents. Any server that handles that works too, like nginx with WebDAV, or an S3-compatible
bucket behind a small proxy. It isn't Bazel's remote cache protocol, so a Bazel cache server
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

## Machines missing each other's hits

The key includes environment set in config, so an absolute path in `env` (like `$HOME/...`) makes
keys differ between machines. Keep env values relative where you can, and check with
`giant why <task>` on both.
