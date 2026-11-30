# 0006. 1.0 promises the config-facing interfaces; the Rust crates stay unstable

Status: accepted

## Context

The workspace carries patches to Slint and femtovg ([0005](0005-vendored-patch-series.md)). A patch does not reach a dependent crate, so no crate can be published, and a Rust shell builds only inside this workspace. Freezing the crates' API would promise something nobody outside a checkout can use, and would freeze public dependencies (Slint's pinned internals, zbus, tokio-util) that move on their own schedule.

## Decision

From 1.0, a break of any of these needs a major version:
- the Slint API: the `@atria` library and every service global, with names, types, directions and documented behaviour;
- IPC: the requests the IPC reference marks stable (among them `reload`, `quit`, `show`, `hide`, `toggle`, `list`, `status`, `call` and `version`), their error codes and exit codes, and the CLI that sends them;
- the conversion of `settings.toml` values;
- the lint names a config writes in `allow(…)`;
- the Nix options: `programs.atria` in the NixOS and home-manager modules, `nixosModules.default`, `homeModules.default`, and the packages `atria` and `default`.

Not promised: the Rust crates (`publish = false`, version numbers without semver meaning), diagnostic requests such as `msg stats`, the test-only requests (`elements`, `activate`, `tap`), the `activity-…` callbacks of service globals, which only the generated activity elements call and which the reference leaves out, and the internal flake outputs.

Before 1.0 a change to a promised interface breaks directly, with no alias or deprecation period, and is called out and marked.

## Consequences

- Every change to a promised interface is listed in the changelog and carries a breaking marker in its commit.
- Rust shells are written in this workspace (`examples/custom-service` shows how).
- Internals can be redesigned freely as long as the promised surface holds.

See [guide reference](../guide/reference/ipc.md).
