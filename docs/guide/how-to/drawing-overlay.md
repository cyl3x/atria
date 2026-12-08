# A drawing overlay

To draw on every output and keep the drawing shown after drawing ends, `atria msg call draw` toggling it:

```slint
import { ExclusiveZone, KeyboardFocus, Layer, LayerWindow, Pointer, PointerInput, Screen } from "@atria/lib.slint";
import { Sketch } from "@atria/sketch.slint";

export global State {
    in-out property <bool> drawing;
}

export component Drawing inherits LayerWindow {
    namespace: "drawing";
    layer: Layer.overlay;
    anchors: { top: true, bottom: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.ignore;
    per-output: true;
    starts-hidden: true;
    shown-while: State.drawing || Sketch.annotated("desktop");
    pointer-input: State.drawing ? PointerInput.all : PointerInput.none;
    keyboard-focus: State.drawing && area.has-hover ? KeyboardFocus.exclusive : KeyboardFocus.none;
    forward-focus: keys;
    background: transparent;

    callback draw();
    draw => {
        State.drawing = !State.drawing;
        Sketch.set-active(State.drawing);
    }
    // Escape with nothing to drop
    callback sketch-nothing-to-cancel();
    sketch-nothing-to-cancel => { root.draw(); }

    for tile in Sketch.tiles("desktop", Screen.x, Screen.y, Screen.width, Screen.height): Image {
        x: tile.x;
        y: tile.y;
        width: tile.width;
        height: tile.height;
        source: tile.image;
    }

    keys := FocusScope {
        key-pressed(e) => {
            if e.text == Key.Escape { Sketch.cancel(); return accept; }
            if e.modifiers.control && e.text == "z" { Sketch.undo(); return accept; }
            reject
        }
        area := TouchArea {
            mouse-cursor: Sketch.cursor;
            pointer-event(e) => { Sketch.pointer-event(e.kind, e.button, self.mouse-x, self.mouse-y, e.modifiers); }
            scroll-event(e) => {
                Sketch.scroll-event(e.delta-y, Pointer.scroll-source, Pointer.scroll-stopped, e.modifiers);
                accept
            }
        }
    }
}
```

**Adapting it**
- To choose a tool, a colour or a fill, call `Sketch.set-tool(SketchTool.…)`, `set-color(…)` and `set-filled(…)`; `redo` takes back an `undo`.
- To write text, choose `SketchTool.text` and, while `Sketch.editing-text`, forward the keys with `Sketch.key-event(e.text, e.modifiers)` and accept them; draw `Sketch.caret` and the `Sketch.text-highlight` rectangles.
- To show the size or the opacity a scroll set, handle `sketch-adjusted(property, value, default)`.
- To draw the pen's nib or the eraser's circle in place of the hidden cursor, read `Sketch.brush` at the pointer while its `kind` isn't `none`.
- To draw the selection, read `Sketch.selection` and its `handles`.
- To draw on another canvas, such as a board, call `Sketch.set-canvas("board")` and ask `Sketch.tiles("board", …)` in a window with an opaque rectangle under the tiles. A canvas is a name; the pointer draws on the edited one, `Sketch.canvas`, and windows can show any number of canvases at once. `Sketch.annotated("board")` tells whether one has annotations, `Sketch.clear("board")` is a step that undo takes back, and `Sketch.discard("board")` frees the canvas with its history.
- To freeze the screen, call `Capture.capture("freeze-" + Screen.name, …)` for the output once an `Appear` saw a frame without the tiles, and show `Capture.still("freeze-" + Screen.name)` under them: `examples/cytria/windows/drawing.slint`.
- To change the defaults (the tool, the sizes, the steps of the wheel), use `[atria.sketch]` in [settings.toml](../reference/settings.md).

**Traps**
- Tiles are in the asking output's coordinates; the selection, its handles, the caret, the highlight and the pointer are in the layout's. Subtract `Screen.x` and `Screen.y` from the selection to place it in a window.
- Without `Sketch.set-modifiers(Keyboard.modifiers)` while the pointer is over the window, Shift and Alt pressed in the middle of a drag reach it only with the next event.
- A still taken before such a frame contains the drawing. It holds 4 bytes a pixel of the output while it is shown, and goes when the window stops asking for it.

Reference: [`Sketch`](../reference/library/Sketch.md), [`SketchTile`](../reference/library/SketchTile.md), [`Pointer`](../reference/library/Pointer.md); the full overlay is cytria's (`examples/cytria/windows/drawing.slint`).
