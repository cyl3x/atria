# 0023. Slint runs on atria's own Wayland layer-shell backend

Status: accepted

## Context

A desktop shell needs layer surfaces, fractional scale, output hotplug, session lock, popups and touch, and Slint ships no platform with them.

## Decision

- `atria-wayland` is a Slint platform on `wayland-client` and smithay-client-toolkit. Every Slint window is a layer surface, or an `xdg_toplevel` when it asks for one (`NormalWindow`), rendered by FemtoVG through one shared EGL context, or with `ATRIA_RENDERER=software` by Slint's software renderer into `wl_shm` buffers.
- It owns the Wayland connection and the event loop the UI thread runs, and knows nothing of what a window shows or when; that is the framework's. Compositor state such as windows and workspaces comes from services.
- It is the one crate that may use `unsafe` freely, for EGL and the shm canvas ([0003](0003-crate-layout.md)).

## Consequences

- Layer-shell behaviour, scale changes, outputs, the session lock and input are ours to get right; the cost is the backend's maintenance, and its benefit is idle at zero wakeups.
- Slint's declarative language and globals fit directly on top.
- A change to Slint's internals can need a vendored patch ([0005](0005-vendored-patch-series.md)).

## Alternatives considered

- gpui: built for one application, no API stability, uncertain layer-shell support.
- Existing Slint layer-shell crates: scale-change panics, no output hotplug, partial popups, or early and stalled.
- iced: styles are per-widget Rust functions and animations are manual.
- GTK4: fine, but the goal is to avoid toolkit-heavy stacks.

See [Wayland platform](../development/wayland-platform.md).
