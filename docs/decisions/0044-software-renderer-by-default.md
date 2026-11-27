# 0044. Windows draw with the software renderer unless `ATRIA_RENDERER=gpu`

Status: accepted (amends [0023](0023-own-layer-shell-backend.md), which chose FemtoVG over EGL as the default renderer)

## Context

A shell redraws small damaged regions: a bar's clock, a hovered button. The software renderer rasterises only that rectangle. The GPU path pays for an EGL context, a swap, a GL driver's threads and GPU memory per window, however little changed.

## Decision

**Windows draw with Slint's software renderer into `wl_shm` buffers. `ATRIA_RENDERER=gpu` opts into FemtoVG over EGL.**

- Unset, `software` or any other value is the software renderer. `software` names the default.
- With `gpu`, a failed EGL setup falls back to software, as before ([0023](0023-own-layer-shell-backend.md)).
- The benchmark's default run measures the software renderer (label `software`); `--gpu` also sets `ATRIA_RENDERER=gpu`.

## Consequences

Measured on a full shell config on a laptop's integrated GPU with Mesa, at 1080p and 4K, against the GPU renderer:

- **Memory:** about 60 MB less resident memory and 25 MB less PSS. The GPU renderer held about 20 MB of GPU memory idle and 65 MB in use; the software renderer holds none.
- **Threads:** about half as many.
- **CPU:** idle 0.09 % against 0.14 %; interacting 1.5 % against 2.8 %.
- **Frame tails:** a bar frame takes at most 2 ms against at most 26 ms; the GL worst case drops a frame at 60 Hz. The frame counts are the same.
- **4K:** still ahead; the CPU margin narrows from 1.7 times to 1.5 times.
- **Output:** the same apart from glyph antialiasing, about 0.1 % of the pixels.
- **No GL driver loads** unless asked for.
- **Breaks:** a config that relied on the GPU renderer without setting the variable now draws in software. A config that sets `ATRIA_RENDERER=software` is unchanged.

**What the software renderer does not draw.** Slint's software renderer (`i-slint-renderer-software` 1.19.0, `lib.rs`) leaves the rotation and scale of an element's `transform-rotation` and `transform-scale` out: its item renderer's `rotate` and `scale` are empty (`// TODO (#6068)`, `// TODO`). The element draws, untransformed. The `examples/` don't use them, and the lint `transform-not-drawn` reports a config that does. The renderer's code shows one more difference: a text draws only inside its element's bounds (`FIXME`, `lib.rs`, in `draw_text`). At a fractional scale such as 1.5 the last pixel column and row, half inside the window, stay empty: a 301×201 window gets a 452×302 buffer and the renderer draws 451×301 (observed in the end-to-end test of a scale change). Nothing else was found; the configs measured rendered the same apart from antialiasing, and nothing more is claimed.

## When the GPU pays

- **Large surfaces redrawn whole every frame at a high resolution,** such as a full-screen fade at 4K. A software frame takes about 15 ms there, at the 60 Hz budget; the GPU's mean is lower, but its worst frame is far longer, about 100 ms.
- **Transforms:** a config that needs `transform-rotation` or `transform-scale` to show draws them only with `ATRIA_RENDERER=gpu`.

## Alternatives

- **GPU by default,** as before: the cost above for every window at rest.
- **Choosing per window:** not needed until a config shows a case.
