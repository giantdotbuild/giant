+++
title = "Containers and Nix"
description = "Image tasks that build after the binaries they copy in, and flake packages in the same task list."
weight = 7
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

On its own, an image task isn't cached: the image lives in the container engine, whose layer cache
already skips unchanged steps.

## Pushing to a registry

With `push`, the image is cached on its build context and kept in the registry:

```toml,name=crates/api/giant.toml
[task.image]
rule = "container_image"
deps = ["//crates/api:api"]
image = "api"
push = "reg.example.com/api"
```

The task builds the image, tags it `reg.example.com/api:<key>` and pushes it. The key covers the
Dockerfile's directory, minus what `.dockerignore` leaves out, and the binaries it copies in. With
nothing changed, the task doesn't run. A machine with an empty cache, like a fresh CI runner, asks
the registry first: when the tag is there, it skips both the build and the push, so deploys can
use the image at that tag.

The registry check uses `skopeo inspect` when skopeo is on the PATH, and `docker manifest inspect`
when it isn't. With podman or buildah, install skopeo: without it the check always misses, and the
image builds and pushes every time.

Base images aren't part of the key. If the Dockerfile says `FROM node:22` and that tag moves, a
skipped build keeps the old base. Pin bases by digest (`FROM node:22@sha256:...`) when that
matters.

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

Tasks key on the tools they run, and a tool from the nix store counts by its store path, so a
cached task reruns when one of its tools changes and not when something else in the environment
does. `flake.lock` and `devenv.lock` don't belong in `[workspace] inputs`: any change to them
would rerun everything.

## Tools giant doesn't install

giant runs whatever is on your PATH; it doesn't download compilers, skopeo or anything else. To
give everyone, CI included, the same tools, pin them with a tool manager and run giant inside it.
With devenv:

```nix,name=devenv.nix
{ pkgs, ... }: {
  packages = [ pkgs.skopeo pkgs.podman pkgs.ruff ];
}
```

With a flake, the same list goes in a dev shell, and CI runs `nix develop -c giant test`:

```nix,name=flake.nix
devShells.x86_64-linux.default = pkgs.mkShell {
  packages = [ pkgs.skopeo pkgs.podman pkgs.ruff ];
};
```

mise works too, with `mise.toml` and `mise exec -- giant test`. Whichever you use, its lock or
config file is a workspace input, so cached results follow the tool versions.
