# 0039. The Nix modules follow nixpkgs' and home-manager's shape; builds use crane; tools come from nixos-unstable, Rust from `rust-toolchain.toml`

Status: accepted (amended by [0047](0047-baseline-build-relinked.md))

## Context

A Wayland shell needs system pieces that only a module can provide: a PAM service for the lock, a greeter command, a portal chooser command. Users should find options where they find them for other programs, and builds must share the cost of Slint's dependencies.

## Decision

- The NixOS and home-manager modules put their configuration under `programs.atria.enable`, as nixpkgs' modules put theirs under `mkIf cfg.enable`. `enable` installs the lock's PAM service, as the lock modules of other shells do. The generated PAM text is written with `mkDefault`, so a host with its own stack can override it. The lock's stack is a deny-list of what must not be there, not an explicit `pam_unix` alone, which would drop account sources (systemd-homed, LDAP, SSSD).
- The flake exports `nixosModules.default` and `homeModules.default`, the names home-manager's flake module uses for reusable modules. A module must evaluate on a nixpkgs older than the flake's; a new option is guarded with `or`.
- Greetd's command is set at `mkOverride 900`: a host's own setting wins and another greeter module's `mkDefault` loses instead of conflicting.
- Builds use crane: the dependencies (Slint takes about a minute) are built once and shared by the package, clippy and test checks.
- Tools (a Slint language server matching our Slint, rust-analyzer, cargo-deny) come from nixos-unstable. Rust comes from `rust-toolchain.toml`, the stable channel and never nightly, through rust-overlay, so a consumer that pins the flake's nixpkgs to a release still builds with the Rust the code is built for. mold links dev builds; package builds keep the default linker.
- The options under `programs.atria` are part of the promised interface ([0006](0006-public-interface-promise.md)).

## Consequences

- Dependencies build once across the checks.
- A consumer's `follows` of nixpkgs does not change the toolchain.
- A module change is checked against an older nixpkgs, not only the flake's.

## Alternatives considered

- `rustPlatform.buildRustPackage` per check: it rebuilds all dependencies three times.
- rust-flake: it builds dependencies per workspace crate and would repeat Slint's build for every crate here.
- Rust from nixpkgs: it changes with each consumer's pin.
