# 0038. A hidden window gives its GPU memory back, and the heap is trimmed after windows go

Status: accepted

## Context

A window keeps what its renderer drew (textures, layers of rounded clips and opacity, shadows, the glyph atlas) for as long as it lives, and hiding it destroys only its surfaces. A shell with many windows that are mostly hidden holds hundreds of MiB of GPU memory. Freed heap also stays resident until the allocator is asked to release it.

## Decision

- When a window hides, after its surfaces are gone, the platform drops its renderer's GPU state (`release_gl`, FemtoVG's `clear_graphics_context` with the context current without a surface). The next show builds it again before the first frame (`restore_gl`, `set_opengl_context`). It is the same pair the GPU-loss recovery uses.
- The component stays, and so does text measurement, which does not use the canvas.
- Every window does this, with no setting.
- After windows go (a reload, outputs removed), the runtime trims the heap once, after the platform has dropped their renderers (`malloc_trim`).

## Consequences

- A hidden window costs its tree and nothing on the GPU; the price is a rebuild of its GL state on show.
- A rebuild that fails draws that window in software.
- Nothing vendored changes: the pair is public renderer API.

See [Wayland platform](../development/wayland-platform.md) and [performance](../performance.md).
