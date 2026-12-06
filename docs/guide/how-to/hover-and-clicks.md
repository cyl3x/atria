# Hover, clicks with any button and wheel steps

Feedback under the pointer, and a control that tells the left, middle and right button apart and takes the wheel.

```slint
import { ClickArea, LayerWindow, Shell } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";

export component VolumeChip inherits LayerWindow {
    namespace: "volume-chip";
    anchors: { top: true, right: true };
    background: transparent;
    width: 120px;
    height: 28px;

    chip := Rectangle {
        // the look follows `has-hover` and `pressed` of the area, with no code
        background: area.pressed ? #404040 : area.has-hover ? #505050 : #303030;
        animate background { duration: 100ms; }
        border-radius: 6px;
        Text { text: Audio.sink.muted ? @tr("muted") : @tr("{} %", round(Audio.sink.volume * 100)); color: white; }
        area := ClickArea {
            mouse-cursor: pointer;
            // left click mutes, middle opens the mixer, right the menu
            clicked-with(button) => {
                if button == PointerEventButton.left { Audio.set-muted(Audio.sink.id, !Audio.sink.muted); }
                if button == PointerEventButton.middle { Shell.toggle("mixer"); }
                if button == PointerEventButton.right { Shell.toggle("menu"); }
            }
            // whole wheel notches, positive away from the user
            stepped(steps) => { Audio.set-volume(Audio.sink.id, Audio.sink.volume + steps * 0.05); }
        }
        // after the area: what comes later in the tree gets the pointer first
        Tooltip { text: @markdown("scroll to change the volume"); }
    }
}
```

- **`has-hover` and `pressed`** of a `TouchArea` are properties to bind a look to; `mouse-cursor` sets the pointer shape. `pressed` is true for the left button only.
- **`ClickArea`** is a `TouchArea` with `clicked-with(button)` (a click with the left, middle or right button; a left click calls `clicked` too), `pressed-with(button)` and `released-with(button)` (a press and its end; every press is followed by a release, a cancelled touch included), `held(button)` (after `hold-delay`, 400 ms, and then every `hold-interval`, 40 ms; zero calls it once) and `stepped(steps)` (whole wheel notches, positive away from the user; touchpad scrolling adds up until a notch's worth).
- **Leave `pointer-event` and `scroll-event` to it.** A handler set there replaces the one that makes the callbacks work ([`click-area-handler-replaced`](../lints.md#click-area-handler-replaced) warns about it). A vertical scroll is the area's, so a list beneath does not also move.
- **Cost.** An idle area costs no wakeup: its timer runs only while a button is down.
- **Order matters.** Of overlapping elements, what comes later in the tree gets the pointer first: a `Tooltip` or a popup goes after the area.
- **Hover belongs to the area on top.** An area under another one loses `has-hover` while the pointer is on the upper one. To keep a panel open while the pointer is on its content, make the content children of the area that opens it: an area inside still gets its own clicks, and the outer one keeps `has-hover`.
- **A window's hover** is `Surface.pointer-over`, true while the pointer is on the window or one of its popups. A touch screen sets nothing: a finger is not a hovering pointer.
- **Tooltips** are Slint's `Tooltip`: [tooltips](tooltips.md).

Reference: [`ClickArea`](../reference/library/ClickArea.md).
