# 0020. atria is a runtime that loads Slint configs; a user's shell and the greeter are configs

Status: accepted

## Context

Shells are personal. A shell as a Rust crate per user means a cargo project and long builds for every change, and no hot reload.

## Decision

- The runtime compiles a config directory of `.slint` files with `slint-interpreter` and connects its windows to services through the `@atria` library's globals.
- The `atria` crate is a library and a thin `main`: `Shell::builder()` starts from the built-in services, `ShellBuilder::service` adds one, `config_dir` and `build` produce a `Shell`, which runs or checks. A custom shell with an extra service is a few lines.
- A user's shell is their config, kept outside the repository; the repository ships example configs. The greeter is a config too ([0034](0034-greeter-under-greetd.md)).
- The interpreter is confined to the `atria` crate. Service crates see plain values ([0009](0009-typed-service-surface.md)), so a compiled mode could replace the interpreter without changing them.

## Consequences

- Configs are declarative, type-checked by the Slint compiler and hot-reloadable.
- The costs are a compile at every start, interpreted bindings and the compiler in the binary; the pipeline manages them ([0022](0022-compile-pipeline.md)).
- A Rust crate config (compiled, typed) is not offered.

## Alternatives considered

- A config as a Rust crate on atria's crates: compiled and typed, but every shell becomes a cargo project with long builds and no hot reload.
- A manifest listing windows: a second place to keep in step with the components.
