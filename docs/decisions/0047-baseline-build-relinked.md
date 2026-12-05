# 0047. atria is built once on the baseline release, relinked to the system's libraries and served from a binary cache

Status: accepted (amends [0039](0039-nix-modules-and-builds.md), whose tools came from nixos-unstable)

## Context

atria links glibc, PAM, fontconfig, libglvnd, PipeWire, wayland and libxkbcommon, and loads plugins through them: the GPU driver, PAM modules, PipeWire's SPA plugins. Built from another nixpkgs than the system's, it misses the system font cache and loads PAM modules built for another glibc. Built from the user's nixpkgs (`follows`), it is a different derivation on every system, so no binary cache hits and every update compiles atria and Slint.

## Decision

- **One build, on the baseline.** `nixpkgs-baseline` is the oldest NixOS release atria supports (26.05). It builds `atria-unwrapped`, the dev shell, the checks and the test tools. A binary runs on the glibc it was built with or a newer one, so the baseline moves only when its release is retired.
- **A relink per system.** `atria` copies `atria-unwrapped` and points its libraries at the calling nixpkgs's (`nix/relink.nix`). The modules relink with the system's `pkgs`, so they need no `follows`.
- **A binary cache.** CI pushes `atria-unwrapped` from `main` to atria.cachix.org and pins each release tag's build. Its libraries are on cache.nixos.org.
- **Forward checks nightly.** The build relinked to the newest nixos-unstable runs the end-to-end test, the lock and greeter VMs and the modules' evaluation each night. Pull requests run the baseline's checks.

## Consequences

- An install on any nixpkgs from the baseline on fetches atria instead of compiling it.
- A system older than the baseline can't run the build.

## Alternatives considered

- **musl, linked statically:** a musl binary can't load the system's glibc-built plugins, and its fontconfig misses the system font cache.
- **A wrapper setting the library path:** every program atria launches would inherit it.
