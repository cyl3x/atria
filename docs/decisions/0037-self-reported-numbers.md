# 0037. Profiling uses external tools; the shell reports its own numbers only when asked

Status: accepted

## Context

A user with a custom config needs to see what it costs without installing profilers. A shell that always measures pays for it at rest.

## Decision

- Everything that runs always is a plain integer where the work happens: a frame counter and a ring of frame times per window, an update counter per service on the UI thread.
- `atria msg stats` reads the rest on request: process memory (PSS and RSS, anonymous and file, the heap), allocator books, threads, CPU, what loading the config cost, each window's size, frames and demand, each service's updates, and caches. `atria check --stats` prints the config-side numbers without a session. The process part is read on the blocking pool, so the UI thread does not wait for `/proc`.
- Per-service costs are counted in `atria-core`, where services run: the supervisor wraps each service's futures and counts polls and wall time. `atria_core::spawn_blocking` replaces tokio's and counts jobs, wall time and the thread's CPU time, attributed to the service by a task-local. Clippy denies tokio's own `spawn_blocking`, and tokio's `fs` feature is off, so no blocking job escapes the count.
- Where CPU time goes and who allocates stay with samply, perf and heaptrack.

## Consequences

- Nothing is paid while nobody looks.
- Blocking work that bypasses the helper is a lint error, so every cost shows in `msg stats`.
- No histograms, traces or in-process profilers are built.

## Alternatives considered

- tokio-console, Tracy or Chrome trace layers: an unstable cfg and extra dependencies; they can be added when a concrete problem needs them.

See [performance](../performance.md).
