# Why giant

## What's this for?

giant started out as a replacement for the justfile I kept copying between projects. A
command runner is great until the repo grows a few services: `just test` runs everything every
time, CI takes ages, and the "only rebuild what changed" logic ends up as shell scripts
comparing git diffs.

The usual answer is Bazel or Buck2. They're really good at what they do, but they ask a lot
before they give anything back: BUILD files everywhere, rules that reimplement your toolchain,
and a fair bit of time before `cargo build` works the way it did yesterday. For a monorepo of a
few services and a few gigabytes, that felt like more than it needs.

So giant tries to sit in between. Day one it's a task runner, about as easy to pick up as just.
When a task gets slow, you tell giant what it reads and writes, and from then on it only reruns
when those files change, restoring outputs from a cache (shared with CI if you want) otherwise.

## What it cares about

- **Five minutes to get going.** `giant init` finds your crates, Go binaries and npm scripts,
  or wraps an existing justfile or Makefile. You can be running tasks before you've read any of
  this.
- **Fast when nothing changed.** Listing tasks takes a couple of milliseconds, and a no-op run
  of 1,000 cached tasks takes around 20ms on my machine.
- **Using your tools as they are.** A Rust task runs `cargo build`, a Go task runs `go build`.
  giant decides whether to run them at all and leaves the incremental compilation to them.
- **Opt-in rigor.** A task without `inputs` behaves like a just recipe. Add `inputs` and
  `outputs` and it's cached and restorable. Use a rule and the inputs are worked out for you.

## How it compares

### just, make, Task

[just](https://github.com/casey/just) is a very good command runner, and giant borrows its
argument syntax (`{{name}}`, `*rest`, `+rest`) - thanks! What just doesn't try to do is skip
work, and giant does: tasks with inputs are cached by content, outputs are restored, and
dependencies run in parallel.

make decides on timestamps, which works until a checkout or a cache restore touches files, and
recursive make across a monorepo is its own adventure. giant hashes content instead, and shares
make's jobserver so `make` and `cargo` running under giant share one `-j` budget (credit to GNU
make for that protocol).

[Task](https://taskfile.dev) is closest in spirit to giant's simple mode and has checksums on
`sources`. giant adds a shared cache with output restore, packages with cross-package deps, and
Starlark rules.

If all you want is a list of commands with arguments, just is probably the better fit.

### Bazel, Buck2, Please

These build the action graph at the level of single compiler invocations, run every action in
a sandbox, and can execute remotely. That makes them hermetic: a cache hit is correct because
an action can't read anything it didn't declare. They're the right tool when the repo is huge,
the build matrix is wide, or correctness across hundreds of engineers matters more than setup
time.

giant works at a coarser grain, one task per `cargo build` or `go build`, and it doesn't
sandbox. A task that reads an undeclared file can get a stale cache hit. The built-in rules
reduce that risk by asking cargo and go which files matter, but nothing enforces it. In
return, there's no toolchain to port and nothing to learn beyond TOML and, if you want, a bit
of Starlark.

Some concrete differences:

| | giant | Bazel / Buck2 |
|---|---|---|
| Unit of work | a task (a command) | an action (one tool invocation) |
| Sandboxing | none | yes |
| Remote execution | no | yes |
| Remote cache | HTTP, `GET`/`PUT` | REAPI / HTTP |
| Config | TOML, Starlark for rules | Starlark everywhere |
| Language support | your existing tools | rules that drive compilers directly |
| Build file generation | `giant init`, built in | Gazelle (Bazel, separate tool), none in Buck2 |

### Pants, Nx, Turborepo, moon

These are closer relatives. Nx and Turborepo cache tasks on hashed inputs and restore outputs,
much like giant does, but they're built around the JavaScript ecosystem. Pants infers
dependencies from imports and has `pants tailor` to generate BUILD files, which inspired
`giant init`'s discoverers. It's quite Python-centric, though, and heavier to run.

giant is language-agnostic and lightweight: a single binary, no daemon, no Node or Python
runtime.

## What giant doesn't do (yet, anyway)

- No sandboxing. Declared inputs are trusted.
- No remote execution, only remote caching.
- Stale files in output directories aren't cleaned up on restore.
- Only tested on Linux so far.
- It's early days. The config format and cache layout may still change.

If you need hermetic builds today, use Bazel or Buck2. If you want just with a cache, a
dependency graph and room to grow, that's what giant is for.
