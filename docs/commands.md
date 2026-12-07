# Commands

```text
giant                          list tasks in this package (and the root)
giant <task> [args] [task...]  run tasks
giant list [--all]             list tasks; --all for every package
giant watch <task> [args]      run, then rerun whenever the task's files change
giant why <task>               explain whether a task would run, and why
giant log <task>               output of a cached task's last run
giant query <expr>             deps(x), rdeps(x) or a pattern, one label per line
giant graph [tasks] [--format tree|dot|mermaid]
giant affected --since <rev> [names] [--run]
giant cache stats|dir|clean
giant cache gc [--max-size 10G] [--max-age 30d] [--dir DIR]
giant cache serve [--addr 127.0.0.1:7878] [--dir DIR] [--token T] [--read-token R]
giant init [names] [--check]   create giant.toml and add the tasks discoverers find
giant completions <shell>      print a completion script (bash, zsh, fish, nu)
```

## Shell completion

Completion offers the tasks of the package you're in, with their descriptions, and the built-in
commands.

```bash
giant completions bash > ~/.local/share/bash-completion/completions/giant
giant completions zsh > ~/.zfunc/_giant        # with fpath+=(~/.zfunc) before compinit
giant completions fish > ~/.config/fish/completions/giant.fish
giant completions nu | save -f ~/.config/nushell/giant.nu   # then `use giant.nu *` in config.nu
```

To pick a task from a list and run it, fzf works well, since `giant list` leaves out the hint
line when piped:

```bash
giant $(giant list | fzf | awk '{print $1}')
```

Without a description, `giant list` shows a task's rule, its command, or `→` and its deps.

## init

`giant init` writes a starter `giant.toml` if there is none: tasks guessed from `Cargo.toml`,
`go.mod` or `package.json`, or one task per recipe of an existing justfile or Makefile. For Rust
and Go it leaves building and testing to the discoverers, which add cached tasks per crate and
module, so a plain `giant //...:test` doesn't run everything twice.

Then it runs the discoverers and adds the tasks they find, creating a `giant.toml` in each
package that needs one:

| Discoverer | Adds |
|---|---|
| `cargo` | per crate, in its directory: a `cargo_binary` task per binary, `test` (`cargo_test`) and `lint` (`cargo_clippy`) |
| `go` | a `go_binary` task per main package, and `test` (`go test ./...`) per module |
| `node` | a task per `package.json` script, run with npm, pnpm, yarn or bun depending on the lock file |
| `docker` | an `image` task per Dockerfile (`docker build`), depending on the binaries it `COPY`s |
| `nix` | a `nix-<package>` task per flake package for this system (`nix build .#package`), if `nix` is installed |

Nix tasks aren't cached by giant either, since Nix has its own store and binary cache. They
are there so `giant` lists them and other tasks can depend on them, like a `docker load` of an
image built with `dockerTools`.

Image tasks aren't cached: an image lives in the Docker daemon, not in a file giant could
restore, and Docker's layer cache already skips unchanged steps. What giant adds is ordering:
`COPY target/release/api /usr/bin/` makes the image depend on the `api` binary task, so
`giant image` builds the binary first.

Add your own in `[workspace] discover`; see [rules](rules.md#discoverers).

```bash
giant init            # run them all
giant init go         # just one
giant init --check    # in CI: list missing tasks, exit 1 if there are any
```

Rerunning is safe: init only adds tasks that aren't there yet, and keeps your edits and
comments. It never removes tasks. When a binary goes away, init warns that its task is broken (any rule
task whose rule fails counts), and `--check` fails, so you can delete it. To keep
init from adding a task back, list it in the package's `ignore_discovered` (see
[config](config.md#package-settings)). A
discoverer that fails (say `go` isn't installed) prints a warning and the others still run.

## Global flags

| Flag | |
|---|---|
| `-j, --jobs N` | Parallelism (default: CPUs, or `[workspace] jobs`). Tasks share it with the tools they run through a jobserver, see below |
| `-f, --force` | Ignore cache hits |
| `-k, --keep-going` | After a failure, keep running tasks that don't depend on it |
| `-n, --dry-run` | Print what would run |
| `-q, --quiet` / `-v, --verbose` | Only errors / also commands and cache decisions |
| `--stream` | Print every task's output as it comes, instead of the live status |
| `-C, --dir DIR` | Run as if started in `DIR` |
| `--events SINK` | Write the event stream as JSON lines to `-` (stdout) or a file |
| `--builtin` | Use the built-in command even if a task has the same name |

## Task names and built-in commands

`giant <name>` always runs your task if one has that name, even when it matches a built-in
command such as `run`, `log` or `watch`. `giant --builtin log build` reaches the built-in.
`giant list` mentions it when a task shadows a command.

## Patterns

| Pattern | Means |
|---|---|
| `build` | `build` in this package, else in the root |
| `:build` | `build` in this package |
| `//svc/api:build` | a task in another package |
| `api:build`, `../lib:build` | relative to this package |
| `//svc/...:test` | `test` in every package under `svc` |
| `//svc/api` | (query, graph) every task in that package |

## affected

`giant affected --since main` lists the tasks touched by changes between `main` and the working
copy, including uncommitted and untracked files. It uses jj when the workspace is in a jj repo,
git otherwise.

A task is affected when a changed file matches its `inputs`, or for a task without `inputs`,
when the file is inside its package. Changing a package's `giant.toml` affects all its tasks;
changing the root one affects everything. Dependents of affected tasks are affected too.

```bash
giant affected --since origin/main test --run   # run the affected `test` tasks
```

## Parallelism

`-j N` is shared by giant and the tools it runs. Tasks get a GNU make jobserver in `MAKEFLAGS`
and `CARGO_MAKEFLAGS`, so `make`, `cargo` (and the rustc processes it starts), `ninja` and others
that support it take slots from the same pool: `giant -j 8` with three `cargo build` tasks runs at
most eight compilers in total. A tool given an explicit `-j` (like `make -j8`) ignores the pool.

For tools without jobserver support, set `cpus` on the task so it takes more than one slot.

## Exit codes

`0` on success. A failing task's exit code is passed through (the first one, if several fail).
`130` after Ctrl-C. `2` for usage and configuration errors.

## Ctrl-C

The first Ctrl-C stops new tasks from starting and interrupts running ones, including their
child processes. A second one kills them and exits. A task attached to the terminal (a lone
task, or one marked `interactive`) handles Ctrl-C itself.

## Event stream

`--events -` (or `[workspace.events] sinks`) writes one JSON object per line:

```json
{"ts":1765065600123,"event":"cache_miss","task":"//:build","key":"9f2c…","reasons":["file src/main.rs changed"]}
```

Events: `build_started`, `task_started`, `cache_hit`, `cache_miss`, `command`, `output`,
`task_finished` (`status`: `ok`, `cached`, `fresh`, `failed`, `skipped`), `build_finished`.
Every event carries `ts`, milliseconds since the Unix epoch.
