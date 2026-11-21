# 0002. `panic = "unwind"`, `thiserror` enums, and an error that classifies its recovery

Status: accepted

## Context

A shell runs for days, and one service failing must not take the desktop with it. The runtime has to decide per failure what to do, which a type-erased error cannot say.

## Decision

- The workspace builds with `panic = "unwind"`. A panic in a handler, a source or a work item of a service is caught and treated as `Retry`.
- Each crate has one error enum written with `thiserror`. A service error implements `Recover`, which returns a `Recovery`:
  - `Retry`: a transient failure; the service restarts after a capped exponential backoff.
  - `Unavailable`: the backend is not there; the service is marked unavailable and restarts when its wait for the backend resolves, not on a timer.
  - `Backoff`: a failure of one work item; only that item backs off and runs again ([0010](0010-work-for-reconciliation.md)). Outside a work item it is `Retry`.
- Fatal errors exist only on the UI thread, outside the supervision.
- Outside input is untrusted and never reaches `unwrap`, `expect`, `panic!` or indexing; lints deny them outside tests.

## Consequences

- An actor lives for one run: an error or a panic drops it, and the next run starts from fresh state.
- A panic in a C callback or in `Drop` while unwinding still aborts, so those paths stay trivial.
- Every service error type carries a classification, even when it is always `Retry`.

## Alternatives considered

- `anyhow` in the binary layer: it erases the type the supervisor needs.
- `snafu`, `error-stack`, `miette`: more machinery than context fields need; config errors get line and column from the TOML parser.

See [coding guidelines](../guidelines/coding.md) and [services](../development/services.md).
