Things the site states or assumes that need a decision before it goes live.

- License. The old repo was Apache-2.0; this one has no LICENSE yet, so the footer has no
  license link.
- Install. The site says `cargo install --locked --git https://github.com/giantdotbuild/giant`
  and `nix profile install github:giantdotbuild/giant`. Both only work once this code is on
  `main` there. Release binaries or Homebrew would go here later.
- Platforms. "Tested on Linux, should work on macOS, Windows not supported" is a guess from the
  code (it uses Unix APIs); CI hasn't run on macOS yet.
- Docker image tasks build with the Dockerfile's directory as context, which breaks for
  Dockerfiles that `COPY target/...` from the repo root. The containers guide says how to change
  it; the discoverer should probably pick the context itself.
- The home page terminal is a real run on a small four-crate demo workspace. Fine to keep, or
  swap for a run on giant itself.
