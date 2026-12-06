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

## Hover to open

`HoverGroup` keeps the state and the timer of panels that open when the pointer rests on a trigger and close after it leaves. The hover areas stay yours: a trigger calls `enter(id)` and `leave(id)`, the panel's content is a child of the area whose hover becomes `held`.

```slint
import { HoverGroup, LayerWindow } from "@atria/lib.slint";

export component Hover inherits LayerWindow {
    namespace: "hover";
    anchors: { top: true, left: true };
    background: transparent;
    width: 200px;
    height: 200px;

    // an id inside `if` can't be read outside it: the panel forwards its hover
    property <bool> panel-hover;
    group := HoverGroup {
        open-delay: 150ms;
        held: root.panel-hover;
        // a panel removed under the pointer reports no exit
        changed active => { root.panel-hover = false; }
    }
    trigger := TouchArea {
        y: 0px;
        width: 100px;
        height: 28px;
        changed has-hover => {
            if self.has-hover { group.enter("wifi"); } else { group.leave("wifi"); }
        }
        Text { text: "wifi"; }
    }
    if group.active == "wifi": panel-area := TouchArea {
        y: 32px;
        width: 160px;
        height: 100px;
        changed has-hover => { root.panel-hover = self.has-hover; }
        Rectangle { background: #303030; Text { text: "networks"; color: white; } }
    }
}
```

- **`open-delay`** (0 ms) is the rest before a panel opens while none is open; a trigger entered while another panel is open switches at once. **`close-delay`** (300 ms) is how long a panel stays after the pointer left the trigger and the panel.
- **`held`** keeps the open panel: its own hover, or a pin (`root.panel-hover || pinned`). Moving from the trigger onto the panel never closes it.
- **`active`** is the open id, empty when closed and when the window hides; `close()` closes at once.
- **Cost.** The one timer runs only while a delay counts.

Reference: [`ClickArea`](../reference/library/ClickArea.md), [`HoverGroup`](../reference/library/HoverGroup.md).
