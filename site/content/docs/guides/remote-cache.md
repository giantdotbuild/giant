+++
title = "Sharing a cache"
description = "Run a small HTTP cache server, let CI fill it, and everyone else gets cache hits."
weight = 8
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

It's plain HTTP: `GET` and `PUT` of `ac/<key>` for task results and `cas/<hash>.zst` for file
contents, compressed with zstd. Any server that handles that works too, like nginx with WebDAV,
and in a bucket the objects use the same paths. It isn't Bazel's remote cache protocol, so a
Bazel cache server won't work as is. giant before 0.2.8 stored blobs uncompressed: newer
versions still read those, older ones miss on blobs stored compressed.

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
compiled Go packages, Rust crates and C or C++ objects are shared through the same remote as task
results, server or bucket. Turn it on with `compilers = true` in `[workspace.cache]`, or for one
run:

```console
$ GIANT_CACHE_COMPILERS=1 giant check
```

For go, tasks get `GOCACHEPROG`, which makes giant go's build cache. A fresh machine downloads the
packages CI already compiled instead of compiling them.

For Rust, install `sccache`. While giant runs, it keeps an sccache server of its own, and tasks
get `RUSTC_WRAPPER=sccache` pointed at it. The server checks the local disk first, then the
remote, and stops when giant does, so no daemon is left behind. Paths are taken relative to the
workspace root, so checkouts in different places share hits. The local copies go in `sccache/` in
giant's cache directory, where `giant cache gc` trims them with the rest.

Incremental builds stay on: sccache caches your dependencies and leaves the crates cargo builds
incrementally alone. In CI, set `CARGO_INCREMENTAL=0` to cache your own crates too. Binaries,
proc-macros and build scripts always compile. Entries from builds with and without
`CARGO_INCREMENTAL=0` don't mix, so CI runs share with each other, and laptops with laptops.

For C and C++, the same server works with CMake: tasks also get `CMAKE_C_COMPILER_LAUNCHER` and
`CMAKE_CXX_COMPILER_LAUNCHER` set to `sccache`. They apply when CMake configures a build
directory, so an existing one keeps the launcher it was configured with. Meson builds from
`meson_build` put sccache in front of the compilers in `CC`, `CXX`, `CC_FOR_BUILD` and
`CXX_FOR_BUILD`; the last two matter in Nix shells, where Meson reads them first.

Anything you've set yourself wins: your own `RUSTC_WRAPPER`, CMake launchers or `GOCACHEPROG`,
and sccache settings like `SCCACHE_DIR` or `SCCACHE_MULTILEVEL_CHAIN`. None of it counts toward
task keys, so machines with and without it share task results. With an S3 remote, sccache needs
`s3:ListBucket` as well as `GetObject` and `PutObject`, or every miss counts as an error.
`giant cache gc --dir` trims sccache's entries on a giant server along with the rest.

Outside giant, the same works by hand: `GOCACHEPROG="giant cache gocacheprog"` for go, and
`SCCACHE_WEBDAV_ENDPOINT=<server>/sccache` with `SCCACHE_WEBDAV_TOKEN` for sccache.

## Gradle

A giant server is also a Gradle HTTP build cache, at `<server>/gradle/`. With `compilers = true`,
`gradle_task` tasks (what `giant init gradle` adds) use it without any change to your build: giant
hands Gradle an init script that sets the remote build cache and turns it on. On moshi, with a
clean checkout and no local Gradle cache, `giant build` took 0.7s against 3.0s, with 11 of 30
tasks from the server.

To use the server from Gradle run outside giant, set it in your settings. Gradle sends the token as
the password of Basic auth; the username can be anything:

```kotlin,name=settings.gradle.kts
buildCache {
    remote<HttpBuildCache> {
        url = uri("http://cache.internal:7878/gradle/")
        isPush = System.getenv("CI") != null
        credentials {
            username = "gradle"
            password = System.getenv("GIANT_CACHE_TOKEN")
        }
    }
}
```

Run Gradle with `--build-cache`, or set `org.gradle.caching=true` in `gradle.properties`. Tasks that
come from the cache show `FROM-CACHE`. `giant cache gc --dir` trims Gradle's entries with the rest.
An S3 remote has no Gradle endpoint.

## Machines missing each other's hits

The key includes environment set in config, so an absolute path in `env` (like `$HOME/...`) makes
keys differ between machines. Keep env values relative where you can, and check with
`giant why <task>` on both.
