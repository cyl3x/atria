# 0022. Configs compile at edition 1.19 with a vendored interpreter; the first load splits the compile, and the heap is trimmed afterwards

Status: accepted

## Context

On a large config the compile is most of the first frame, and the compiler's state kept by the interpreter is most of the heap. Slint's edition changes layout semantics.

## Decision

- Configs compile at Slint's edition 1.19: an element made by `if` or `for` sizes its parent like any other, a box layout measures wrapping text at its cell's width, and a binding loop inside a longer one is an error. This avoids layouts that collapse by one pixel when built by `if`.
- The vendored interpreter ([0005](0005-vendored-patch-series.md)) drops the compiler's state (type loaders, a deep copy of the unmodified loader, the public components' object tree) from a compiled definition. It also lists the globals a definition references ([0014](0014-lifetime-by-reference-work-by-use.md)) and offers deferred initialisation and the global property handle ([0017](0017-linked-globals-and-shared-state.md)).
- Startup split: when `shell.slint` only re-exports its windows, windows that show at once compile first, and windows that start hidden, bind `shown-while` or inherit `Logic` compile after the first frame, together with globals and structs. Lock windows compile in the first step. A command or IPC request that arrives sooner compiles the rest first. Anything the parse cannot classify stays in the first compile, so the worst case is no gain, not a missing window.
- After a compile and after windows go, the runtime asks glibc to release freed heap pages once, so the compiler's transient allocations do not stay resident ([0038](0038-hidden-window-releases-gpu.md)).

## Consequences

- The first frame waits only for what shows at once.
- Both compiles belong to one config, and the errors of either are reported.
- A config written for another edition may need layout fixes; `atria check` reports compile diagnostics.

## Alternatives considered

- Caching compiled state: the compiler cannot serialise it.
- A compiled mode that builds a config with `slint-build` into its own binary: a build per change.

See [performance](../performance.md).
