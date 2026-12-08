+++
title = "Python"
description = "Cached pytest, ruff and type checks per project, with uv, poetry, pdm or a plain virtualenv."
weight = 4
+++

## Set it up

```console
$ giant init python
added //:lint
added //:test
added //:typecheck
```

Each project with a `pyproject.toml` gets the checks it's set up for:

| Task | Runs | When |
|---|---|---|
| `test` | `pytest` | pytest is configured or a dependency, and the project has `test_*.py` files |
| `lint` | `ruff check` | ruff is configured or a dependency |
| `typecheck` | `pyright`, or `mypy` | either has settings in `pyproject.toml` or its own config file |

```toml,name=giant.toml
[task.test]
rule = "python_tool"
tool = "pytest"
```

`python_tool` runs the tool with `uv run`, `poetry run` or `pdm run`, picked by the nearest lock
file. A tool the project doesn't depend on, like ruff installed through pre-commit, runs from your
PATH. Without a lock file, everything runs from the PATH, so activate your virtualenv first.

## Workspaces

In a uv workspace, each member with tests of its own gets a `test`. Lint and type checks stay at
the workspace root, where they're configured and cover every member. A `pyproject.toml` inside
another project that isn't a workspace member, like a test fixture, gets no tasks.

A project's tasks rerun when its files change, when the lock file changes, or when a local project
it depends on changes. On poetry's own repo:

| `giant test` | Time |
|---|---|
| First run | 10.1s |
| Nothing changed | 0.0s |
| A source file changed | 10.4s |

Bytecode, tool caches (`.pytest_cache`, `.mypy_cache`, `.ruff_cache`) and virtualenvs named
`.venv` or `venv` never count as changes, even in repos that don't ignore them.

## Passing flags

To change how a tool runs, edit `tool`. The rule keeps the inputs and the runner:

```toml,name=giant.toml
[task.test]
rule = "python_tool"
tool = "pytest -n auto"
```

If your tests need extras or every workspace package installed (`uv sync --all-extras
--all-packages`), sync that way once before running giant: `uv run` keeps what's installed.
