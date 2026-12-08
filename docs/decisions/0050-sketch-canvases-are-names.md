# 0050. Sketch canvases are names

Status: accepted (amends [0048](0048-sketch-document-in-a-service.md))

## Context

[0048](0048-sketch-document-in-a-service.md) holds two documents, `desktop` and `board`, and shows the edited one. A config that annotates in a second place has to borrow the board and clear it, and a clear is one undoable step: an undo brings the borrowed content back. A window cannot show one canvas while another is edited.

## Decision

- **A canvas is a name the config picks.** `Sketch.canvas` is the edited canvas, `"desktop"` until `set-canvas` names another. A document exists once something is drawn on its canvas; no cap on the count, since names come only from the config.
- **Tiles name their canvas.** `Sketch.tiles(canvas, x, y, width, height)` answers any canvas, so windows can show several at once; input reaches the edited one. A name with no document answers empty and creates nothing.
- **Damage is per canvas.** The service keeps each canvas's tiles apart and rasters only an ask whose canvas changed or has no tiles. The stroke in progress and the typed text belong to the edited canvas. `set-canvas` damages only the canvas it leaves.
- **`annotated(canvas)` is a function over the state,** answered in the frame that asks. It declares no reads, so a bar that calls it is not waited on for a frame per raster job.
- **`discard(canvas)` frees a canvas** with its document and history. `clear` stays one undoable step. The edited canvas keeps its name and is empty after, as a new one.

## Consequences

- An annotator draws on a canvas of its own and discards it, and the person's board is untouched.
- Memory is one tile set per canvas and output that a window asks for, and one document per canvas with a drawing.
- The `SketchCanvas` enum and the `annotated` property are gone ([MIGRATION.md](../../MIGRATION.md)).

## Alternatives considered

- A cap on the canvases: a refused `set-canvas` would send strokes to the previous canvas without a word.
- `clear` for the annotator's cleanup: it is undoable, so an undo during an annotation brings back what was cleared.
