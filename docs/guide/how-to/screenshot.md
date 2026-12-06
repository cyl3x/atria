# A screenshot tool

To freeze the output, drag a region, adjust its edges and corners, and press Return to save it:

```slint
import { AreaPicker, AttemptStatus, KeyboardFocus, Layer, LayerWindow, Screen, Surface } from "@atria/lib.slint";
import { Capture, CaptureKind } from "@atria/capture.slint";
import { Clock } from "@atria/clock.slint";

export component Screenshot inherits LayerWindow {
    namespace: "screenshot";
    layer: Layer.overlay;
    anchors: { top: true, bottom: true, left: true, right: true };
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    escape-hides: true;
    forward-focus: keys;
    // only the output the call came from shows the picture
    per-output: true;
    background: transparent;

    property <bool> own;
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
        picker.clear();
        Capture.discard();
    }

    if root.own && Capture.has-still: Image {
        source: Capture.still;
        image-fit: fill;
    }
    if picker.has-area: Rectangle {
        x: picker.area-x;
        y: picker.area-y;
        width: picker.area-width;
        height: picker.area-height;
        border-color: white;
        border-width: 1px;
    }
    Text {
        y: 6px;
        text: Capture.save-attempt().status == AttemptStatus.done ? @tr("saved to {}", Capture.saved-path)
            : Capture.save-attempt().status == AttemptStatus.failed ? @tr("failed: {}", Capture.save-attempt().failure.detail)
            : "";
        color: white;
    }
    keys := FocusScope {
        // Return or Space picks; Escape, which the picker rejects, hides the window
        key-pressed(event) => { return picker.press(event); }
        picker := AreaPicker {
            mouse-cursor: crosshair;
            picked => {
                // logical rectangle to the still's pixels
                Capture.save-region(
                    "~/Pictures/screenshot-" + Clock.format(Clock.now, "%Y%m%d-%H%M%S") + ".png",
                    {
                        x: round(self.area-x / 1px * root.factor),
                        y: round(self.area-y / 1px * root.factor),
                        width: round(self.area-width / 1px * root.factor),
                        height: round(self.area-height / 1px * root.factor),
                    });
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
- To save as soon as the button is released, for a tool without adjusting, save in `released` instead of `picked`. `picker.clear()` and `picker.set-area(…)` reset or set the region (a window's box, say). `AreaPicker` works on the window's own output.
- To open it from a key, use `atria msg call screenshot` ([a key binding](key-binding.md)).
- To pick a window or a whole output from a toolbar, see [`examples/gnotria/screenshot.slint`](../../../examples/gnotria/screenshot.slint).

**Traps**
- A region is in the still's pixels, not logical ones.
- `Capture.still` is the whole source at its pixels: a counting window that reads it keeps it, so read it only while the overlay is shown.
- Hiding right after `save` is safe: the still is held until the file is written.

Reference: [`Capture`](../reference/library/Capture.md), [`CaptureTarget`](../reference/library/CaptureTarget.md), [`CaptureRegion`](../reference/library/CaptureRegion.md), [`CaptureFailureReason`](../reference/library/CaptureFailureReason.md).
