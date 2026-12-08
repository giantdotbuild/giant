+++
title = "Gradle"
description = "Build and test tasks for Gradle builds, with Gradle's build cache shared through giant's server."
weight = 5
+++

## Set it up

```console
$ giant init gradle
added //:build
added //:test
```

Each Gradle build gets `build`, which runs `assemble`, and `test`:

```toml,name=giant.toml
[task.build]
rule = "gradle_task"
tasks = "assemble"

[task.test]
rule = "gradle_task"
```

A build is a directory with a `settings.gradle(.kts)` or `build.gradle(.kts)`. Subprojects and
`buildSrc` sit inside it and are part of it, so they get no tasks of their own. Builds side by side,
like `android/` and `backend/`, each get theirs.

`gradle_task` runs `./gradlew` when the build has a wrapper and `gradle` from your PATH when it
doesn't. `tasks` is what to run, defaulting to the task's name, so you can add your own:

```toml,name=giant.toml
[task.lint]
rule = "gradle_task"
tasks = "check -x test"
```

## Caching

These tasks always run, because Gradle already knows which of its tasks are up to date. What giant
adds is sharing Gradle's build cache. With `compilers = true` in `[workspace.cache]` and an HTTP
remote, giant hands Gradle an init script that points its build cache at the server's `/gradle/`
endpoint and turns it on. Your `settings.gradle.kts` stays as it is.

On moshi, with a clean checkout and no local Gradle cache:

| `giant build` | Time |
|---|---|
| Nothing in the cache | 3.0s |
| Outputs on giant's server | 0.7s, 11 of 30 tasks from the cache |

Uploads follow `upload` (or `GIANT_CACHE_UPLOAD`), and `GIANT_CACHE_TOKEN` goes along as the
password. An S3 remote has no Gradle endpoint, so with one giant leaves Gradle's cache settings
alone. To use the server from Gradle run outside giant, see
[Gradle](@/docs/guides/remote-cache.md#gradle) in the remote cache guide.

## Parallelism

Gradle gets `--max-workers` set to giant's `-j`, so `giant -j 4` caps Gradle's parallel work at
four, the same as the rest of the run.
