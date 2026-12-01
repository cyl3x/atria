# 0003. One crate per service, the framework and the library in one crate, the Wayland platform on its own

Status: accepted

## Context

Heavy dependencies (PipeWire, BlueZ, numbat) should stay where they are used, builds and tests should be fast, and `unsafe` code should be easy to audit.

## Decision

- The workspace has four groups under `crates/`:
  - `base`: `core` (the actor runtime, derives' traits, processes, secrets, text limits), `macros`, `dbus`, `ipc`, `lease`, `pictures`;
  - `runtime`: `atria` (the runtime, the CLI and the library), `framework` (windows, surfaces and the `@atria` library's Slint files for windows and input) and `wayland` (the platform);
  - `services`: one crate per service, each owning its globals' Slint files, which are generated from its Rust types;
  - `testing`: the headless kit, the end-to-end kit and the fakes.
- A service crate depends on `atria-core` and the base crates, not on the UI, the runtime or another service. The exception is a backend crate on the crate that defines the shape it fills (`atria-sway`, `atria-hyprland` and `atria-niri` on `atria-compositor`).
- The Slint library and the framework are one crate, because Slint generates its types in the crate that compiles the files.
- `unsafe_code` is `deny` for the workspace. A crate or item that needs it names the place and the reason with `#[expect(unsafe_code, reason = "…")]`: the Wayland platform (EGL, the shm canvas), the heap trim, and a test interposer.

## Consequences

- A service builds and tests alone, and the compiler enforces that services do not reach each other.
- A new service is a new crate, registered with the runtime ([0008](0008-actor-service-model.md)).
- `unsafe` appears in a handful of named places, each with a reason that lint checks.

## Alternatives considered

- One services crate with modules and feature flags: heavy dependencies would build together and the independence would be a convention.

See [architecture](../architecture.md) and [services](../development/services.md).
