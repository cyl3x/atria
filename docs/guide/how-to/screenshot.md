# A screenshot tool

To freeze the output, drag a region, and save or copy it:

```slint
import { AttemptStatus, KeyboardFocus, Layer, LayerWindow, Screen, Surface } from "@atria/lib.slint";
import { Capture, CaptureKind } from "@atria/capture.slint";
import { Clock } from "@atria/clock.slint";

export component Screenshot inherits LayerWindow {
    namespace: "screenshot";
    layer: Layer.overlay;
    anchors: { top: true, bottom: true, left: true, right: true };
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    escape-hides: true;
    // only the output the call came from shows the picture
    per-output: true;
    background: transparent;

    property <bool> own;
    property <length> sel-x;
    property <length> sel-y;
    property <length> start-x;
    property <length> start-y;
    property <length> end-x;
    property <length> end-y;
    property <bool> dragging;
    // the still's pixels per logical pixel
    property <float> factor: Capture.still-width / max(root.width / 1px, 1);

    // `atria msg call screenshot`
    callback screenshot();
    screenshot => {
        root.own = true;
        // asked before the window is shown, so the picture never contains the overlay; the request
        // holds the still until `Capture.discard()`
        Capture.capture({ kind: CaptureKind.output, id: Screen.name });
        Surface.show();
    }

    callback hidden();
    hidden => {
        root.own = false;
        Capture.discard();
    }

    if root.own && Capture.has-still: Image {
        source: Capture.still;
        image-fit: fill;
    }
    if root.dragging: Rectangle {
        x: root.sel-x;
        y: root.sel-y;
        border-color: white;
        border-width: 1px;
        width: abs(root.end-x - root.start-x);
        height: abs(root.end-y - root.start-y);
    }
    Text {
        y: 6px;
        text: Capture.save-attempt().status == AttemptStatus.done ? @tr("saved to {}", Capture.saved-path)
            : Capture.save-attempt().status == AttemptStatus.failed ? @tr("failed: {}", Capture.save-attempt().failure.detail)
            : "";
        color: white;
    }
    TouchArea {
        mouse-cursor: crosshair;
        pointer-event(event) => {
            if event.kind == PointerEventKind.down && event.button == PointerEventButton.left {
                root.dragging = true;
                root.start-x = self.mouse-x;
                root.start-y = self.mouse-y;
                root.sel-x = self.mouse-x;
                root.sel-y = self.mouse-y;
            } else if event.kind == PointerEventKind.up && root.dragging {
                root.dragging = false;
                // logical rectangle to the still's pixels
                Capture.save-region(
                    "~/Pictures/screenshot-" + Clock.format(Clock.now, "%Y%m%d-%H%M%S") + ".png",
                    {
                        x: round(min(root.start-x, self.mouse-x) / 1px * root.factor),
                        y: round(min(root.start-y, self.mouse-y) / 1px * root.factor),
                        width: round(abs(self.mouse-x - root.start-x) / 1px * root.factor),
                        height: round(abs(self.mouse-y - root.start-y) / 1px * root.factor),
                    });
            }
        }
        moved => {
            if root.dragging {
                root.end-x = self.mouse-x;
                root.end-y = self.mouse-y;
                root.sel-x = min(root.start-x, self.mouse-x);
                root.sel-y = min(root.start-y, self.mouse-y);
            }
        }
    }
}
```

**Adapting it**
- To capture an output or a window, call `Capture.capture({ kind: CaptureKind.output, id: Screen.name })`, or `CaptureKind.toplevel` with a window's `id` from `Capture.windows` or `Compositor.windows` (and check `Capture.windows-supported`).
- To keep the overlay out of the picture, call `capture` before `Surface.show()`, and `Capture.discard()` from `hidden()`.
- To save a region, convert logical pixels to the still's: multiply by `Capture.still-width` over the window's width. `Capture.save` and `copy` take the whole still, `save-region` and `copy-region` a `CaptureRegion`.
- To say how it ended, read `Capture.save-attempt()` (with `saved-path`) and `copy-attempt()`.
- To open it from a key, use `atria msg call screenshot` ([a key binding](key-binding.md)).
- To pick a window or a whole output from a toolbar, see [`examples/gnotria/screenshot.slint`](../../../examples/gnotria/screenshot.slint).

**Traps**
- A region is in the still's pixels, not logical ones.
- `Capture.still` is the whole source at its pixels: a counting window that reads it keeps it, so read it only while the overlay is shown.
- Hiding right after `save` is safe: the still is held until the file is written.

Reference: [`Capture`](../reference/library/Capture.md), [`CaptureTarget`](../reference/library/CaptureTarget.md), [`CaptureRegion`](../reference/library/CaptureRegion.md), [`CaptureFailureReason`](../reference/library/CaptureFailureReason.md).
