# 0026. Capture is one job at a time in shared memory, scaled and encoded off the runtime; the screenshot tool is a config

Status: accepted (amended by [0049](0049-capture-keeps-stills-by-name.md))

## Context

`Capture` serves live previews for a chooser and a frozen full-resolution still for a screenshot tool, from `ext-image-copy-capture-v1` (`zwlr_screencopy_manager_v1` where it is missing). Frames are large, and every live capture makes the captured window repaint.

## Decision

- One capture runs at a time, a still before previews, through one `wl_shm` pool the size of the largest frame so far. Memory is one frame plus the previews, however many targets exist. The pool is dropped when nothing previews.
- Scaling and conversion run on the blocking pool, reading the frame in bands from the pool's memfd with `read_at`: no mapping and no `unsafe`. The scale is a box filter by integer position; previews are thumbnails.
- A session is made per frame, because constraints are re-sent for every session anyway and a long-lived one would need its buffer changes tracked.
- Previews are an ask with an interval, never faster than 100 ms, taken round robin; each target is taken once when its row appears.
- Pixels stay in memory and go only where an action names: a file written `0600`, or the clipboard.
- The screenshot tool is a config: freeze the focused output with `Capture`, show an overlay window once the still exists, pick a region in the still's pixels, then save or copy. It needs nothing from the runtime beyond `Capture` and a window.

## Consequences

- Capturing in parallel would multiply the pool and gain nothing: the compositor renders captures one after another.
- A few events per frame are the price of a session per frame.
- Window mode of a screenshot tool needs window geometry, which `Compositor` provides.

## Alternatives considered

- A resampling library for previews: more code and CPU for thumbnails.
- A screenshot service: the steps are `Capture` and a window.

See [Wayland platform](../development/wayland-platform.md).
