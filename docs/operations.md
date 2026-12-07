# Operations

Running giant day to day: what it keeps on disk, the shared cache, CI, and what to do when a
task runs (or doesn't) and you can't tell why.

## What giant keeps where

| Where | What | Safe to delete? |
|---|---|---|
| `~/.cache/giant` | The cache: action results (`ac/`) and file contents by hash (`cas/`). Shared by every checkout on the machine | Yes, things just rerun |
| `.giant/` in the workspace root | Last run per task, memoized rule results, a stat cache that saves rehashing unchanged files | Yes |

`giant init` adds `.giant/` to the root `.gitignore` in a git or jj repo. The cache directory
moves with `GIANT_CACHE_DIR`, `XDG_CACHE_HOME` or `[workspace.cache] dir`.

## Keeping the cache in check

The local cache grows until you trim it:

```bash
giant cache stats                  # entries and size
giant cache gc                     # drop entries unused for 30 days
giant cache gc --max-size 10G      # and then the least recently used until it fits
giant cache clean                  # delete it all
```

`gc` keeps file contents written in the last hour, so it's fine to run while builds are going.
The cache commands work on the cache of the workspace you're in, or on any directory with
`--dir`. On a CI runner with a persistent disk, a daily `giant cache gc --max-size 20G` keeps it
tidy.

## A shared cache

giant speaks plain HTTP to a remote cache: `GET` and `PUT` of `ac/<key>` and `cas/<hash>`. It
ships with a small server:

```bash
giant cache serve --addr 0.0.0.0:7878 --dir /var/cache/giant --token "$CI_TOKEN" --read-token "$DEV_TOKEN"
```

Then point the workspace at it:

```toml
[workspace.cache]
remote = "http://cache.internal:7878"
```

Clients send `GIANT_CACHE_TOKEN` as a bearer token. `--token` allows reading and writing,
`--read-token` only reading, so a common setup is the write token in CI and the read token on
laptops. Without `--token`, anyone who can reach the server can read and write.

`GIANT_REMOTE_CACHE` overrides the URL (empty turns the remote off for one run), and
`GIANT_CACHE_UPLOAD=0` or `1` overrides `upload`.

How it behaves:

- giant checks the local cache first, then the remote, and keeps what it downloads locally.
- Successful runs are uploaded unless `upload = false` or `GIANT_CACHE_UPLOAD=0`. With a read
  token, set one of those too, or every upload gets refused (with a warning).
- If the remote is unreachable, giant warns once and carries on with the local cache.
- The server checks that uploaded file contents match their hash. It can't check that an action
  result is honest, so anyone with the write token can put bad results in the cache. Keep that
  one in CI, and keep the server off the public internet.

The built-in server stores plain files and doesn't evict anything itself. Trim it with a daily
`giant cache gc --dir /var/cache/giant --max-size 100G` (it works outside a workspace). The
server records when entries were last read, so that drops the least recently used. Any other HTTP server that supports `GET` and `PUT` works too, e.g. nginx
with WebDAV, or an S3-compatible bucket behind a small proxy.

## CI

A typical pipeline, with the remote cache configured in `giant.toml`:

```bash
export GIANT_CACHE_TOKEN=…             # from your CI secrets

giant init --check                     # every crate, binary and script has a task
giant check                            # or whatever your "everything" task is
```

On pull requests, `affected` skips packages the change doesn't touch:

```bash
giant affected --since origin/main test --run
```

That needs the base revision in the clone, so fetch with enough depth (or `fetch-depth: 0` on
GitHub Actions). With the remote cache warm, untouched tasks are cache hits anyway, so
`affected` mostly saves the time it takes to check them.

For CI dashboards, `--events ci-events.jsonl` writes every cache decision and task result as
JSON lines. The exit code is the first failing task's.

## Troubleshooting

When a task reruns and you think it shouldn't, or doesn't and you think it should:

```bash
giant why build          # what changed since the last run
giant -v build           # print commands and cache decisions while running
giant log build          # output of the last run, cache hit or not
giant -f build           # ignore the cache for this run
giant -n check           # show what would run, without running it
```

Some common causes:

- **It never caches.** The task has no `inputs`. Without them, giant treats it like a just
  recipe.
- **It reruns every time.** Something in `inputs` changes on every run, often a file the task
  writes itself. Make it an output, or exclude it with `!pattern`.
- **It caches when it shouldn't.** The task reads something it doesn't declare. Add it to
  `inputs`, or use a rule that works out the inputs for you.
- **Different machines miss each other's cache.** The key includes environment set in config,
  so an absolute path in `env` (like `$HOME/...`) makes keys differ between machines. Keep env
  values relative where you can.
- **A rule seems stuck on an old result.** Rule results are memoized in `.giant/rules`. Deleting
  that directory makes every rule run again.

If you hit something that looks like a bug, please open an issue with `giant why` output and the
task's config. Thanks!
