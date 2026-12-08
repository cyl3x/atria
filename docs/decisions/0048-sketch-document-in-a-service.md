# 0048. Sketch is a service that holds the document and answers tiles

Status: accepted (amended by [0050](0050-sketch-canvases-are-names.md))

## Context

A drawing overlay shows one document on every output and is edited from windows on any of them. Its model needs a vector rasteriser, and the runtime links no drawing crates ([0003](0003-crate-layout.md)). A pointer at 1000 Hz must cost less than the frames it can show.

## Decision

- **The document lives in the service,** one per canvas (`desktop`, `board`), each with its own history of 256 steps. The windows send pointer, scroll and key events as actions and show what the service publishes. The model is plain code the actor drives; the service has no style.
- **Coordinates.** Points and rectangles are in the layout's space; a window's pointer points arrive in it through `window_point`. Only tiles are output-local, because each ask is for one output.
- **Tiles are a query.** `Sketch.tiles(x, y, width, height)` carries the output's place and, from `window_scale`, the window's scale. The service learns the shown outputs from the asks. Each ask has its grid anchored at its origin, 240 logical pixels a side (a multiple of 120, so a tile lands on whole device pixels at every fractional scale step). Only tiles with content exist, and a tile that a job leaves unchanged keeps its pixels, so the repeater redraws what changed. An ask that is not a size (NaN, negative, beyond 16384 pixels, a scale outside 0.25 to 8) has no tiles.
- **Pacing by presentation.** The handlers do constant work and note the damage. One raster job runs on the blocking pool over the damage since the previous job. After a job's answer is published the next may start once the windows that show `Sketch` have presented a frame (`Ui::after_presented`), or after 33 ms. A hidden window or a discarded frame releases it at once. At 1000 Hz this costs one raster per frame instead of one per event.
- **Work by use.** Nothing runs and no tile is held while no window asks. The document stays.
- **Options** are the user's preferences, the `[atria.sketch]` table of `settings.toml`, read once per process like the lock's methods.
- **A freeze** of the desktop is a named still per output (`Capture.capture("freeze-" + Screen.name, …)`), taken after an `Appear` wait that hides the tiles, with the annotations drawn above it. The service has no part in it.

## Consequences

- A config that draws is a window with the tiles, a `TouchArea` that forwards events and its own chrome.
- The document and its raster are tested without a window, and the pacing with a platform whose frames never come.
- Pixels are held twice while shown, in the service's tiles and in the UI's pictures.

## Alternatives considered

- A runtime global with the drawing crates in `atria`: it links them for every shell.
- The tiles as a view's rows: the service would get no output geometry or scale, and every window would receive every output's tiles.
- A job per event: 58.6 % of a core at 1000 Hz against 8.2 % paced by frames.
- A fixed gap between jobs: it can't follow a high-refresh output.
