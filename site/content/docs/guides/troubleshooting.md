+++
title = "Troubleshooting"
description = "When a task runs and you think it shouldn't, or doesn't and you think it should."
weight = 10
+++

## The tools

```console
$ giant why build      # what changed since the last run
$ giant -v build       # print commands and cache decisions while running
$ giant log build      # output of the last run, cache hit or not
$ giant -f build       # ignore the cache for this run
$ giant -n check       # show what would run, without running it
```

`why` is the one to start with:

```console
$ giant why //crates/api:test
crates/api:test: will run
  - file crates/auth/src/lib.rs changed
```

## Common causes

**It never caches.** The task has no `inputs`. Without them, giant treats it like a just recipe.

**It reruns every time.** Something in `inputs` changes on every run, often a file the task
writes itself. Make it an output, or exclude it with `!pattern`.

**It caches when it shouldn't.** The task reads something it doesn't declare. Add it to `inputs`,
or use a rule that works the inputs out.

**Machines miss each other's cache.** An absolute path in `env` (like `$HOME/...`) makes keys
differ between machines. `giant why` on both shows what differs.

**A rule seems stuck on an old result.** Rule results are memoized in `.giant/rules`. Deleting
that directory makes every rule run again.

## Starting over

Everything giant keeps is safe to delete. `.giant/` in the workspace root holds the last runs and
rule results, and `giant cache clean` empties the cache.

If you hit something that looks like a bug, please open an issue with the `giant why` output and
the task's config. Thanks!
