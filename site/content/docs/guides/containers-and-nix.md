+++
title = "Containers and Nix"
description = "Image tasks that build after the binaries they copy in, and flake packages in the same task list."
weight = 6
+++

## Dockerfiles

`giant init docker` adds an `image` task per `Dockerfile` (and `Dockerfile.*` or `*.Dockerfile`
variants). When the Dockerfile copies in something a cargo or Go binary task builds, the image
depends on it:

```toml,name=crates/api/giant.toml
[task.image]
rule = "container_image"
deps = ["//crates/api:api"]
image = "api"
```

`container_image` builds with the first of docker, podman and buildah on your PATH, so the same
task works for a teammate who only has podman. To pick one, set `tool`; anything that takes
`build -f <file> -t <image> .` works, like `tool = "docker buildx"` or `tool = "nerdctl"`. For a
Dockerfile with another name, the task has `dockerfile = "Dockerfile.ci"`.

The build context is the Dockerfile's directory. If your Dockerfiles expect the repo root as the
context, replace the rule with your own `run` (init won't touch it again), for example
`run = [["docker", "build", "-f", "crates/api/Dockerfile", "-t", "api", "."]]` with `dir = "//"`.

Image tasks aren't cached by giant. The image lives in the container engine, whose layer cache
already skips unchanged steps. To skip building and pushing an image that's already in a registry,
tag it with `$GIANT_KEY` and add an
[`exists` check](@/docs/concepts/caching.md#results-kept-elsewhere).

## Nix

`giant init nix` adds a `nix-<package>` task per flake package for the current system, running
`nix build .#<package>`. They aren't cached by giant either, since Nix has a store and binary
cache of its own. They're there so they show up in `giant`, and so other tasks can depend on
them. For example, loading an image built with `dockerTools`:

```toml,name=giant.toml
[task.load]
deps = ["nix-image"]
run = "docker load < result"
```

If `nix` isn't installed, the discoverer quietly finds nothing.

## Lock files

Put `flake.lock` or `devenv.lock` in `[workspace] inputs` (init does it when it creates the
workspace), so cached tasks rerun when the toolchain changes underneath them.
