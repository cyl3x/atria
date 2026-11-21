# 0008. A service is a supervised actor declared with `#[service]`; processes go through one driver; extensions are crates and config sources

Status: accepted

## Context

Every service needs the same plumbing: a loop that waits on its sources, a mapping from demand to timers and watchers, supervision, backoff, availability and metrics. Written by hand per service, it is where most of the code and most of the mistakes are.

## Decision

- A service is an actor: a value made by `start(config, ctx)`, typed action handlers, and work declared by `work_for(&demand)` ([0010](0010-work-for-reconciliation.md)). Handlers run one at a time on a `LocalSet` of the services thread.
- The `#[service]` attribute on the impl block checks the handler signatures itself, points at the method that is wrong, and expands to `Actor` and `Service` impls over the builder API. A builder alone would accept a handler with a wrong argument type and never call it. Handlers may be plain `fn`s, so clippy's `unused_async` stays quiet.
- The runtime layers the rest: supervision and backoff from `Recover` ([0002](0002-panic-unwind-and-recovery-classes.md)), availability, an ordered mailbox that flushes pending demand before each action, a bounded queue while unavailable, coalescing of keyed actions, a D-Bus timeout policy, per-name metrics. The layers are internal.
- A service has three parts: drivers (what wakes it: a timer, a file watch, a process, a connection), logic, and a lifecycle. Drivers and lifecycle are one code path.
- Running a program goes through one driver, `Process` in core: once, with a time limit, bounded stdout and a tail of stderr, or followed by line. It leads a process group that is killed with `SIGKILL` when dropped, timed out or stopped.
- Extensions are Rust service crates, built into a shell through `ShellBuilder::service`, and config-defined script services (`Sources`). There is no WASM or dynamic-library interface.

## Consequences

- A service's plumbing is small and declarative; domain code is plain methods, testable by calling a handler and reading `ctx.published()`.
- `SIGKILL` at once, with no grace period: a source's command is a read, and a command that must clean up is not a source.
- An extension that is not a crate or a config source needs a change to this record.
- The binary grows by tens of kilobytes per service, and a service adds compile time of its own.

## Alternatives considered

- A hand-written `select!` loop per service: the plumbing is repeated and unsupervised sources creep in.
- The builder without the macro: wrong signatures compile and are silently ignored.
- WASM or dynamic-library plugins: an ABI to maintain for a use no one has.

See [services](../development/services.md) and [architecture](../architecture.md).
