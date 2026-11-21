# A window that asks for consent

A dialog that acts only on a deliberate key or click, and a destructive button that needs a second press.

```slint
import { Armed, KeyboardFocus, Layer, LayerWindow, Shell } from "@atria/lib.slint";
import { Session, SessionActionKind } from "@atria/session.slint";

export component Confirm inherits LayerWindow {
    namespace: "confirm";
    layer: Layer.overlay;
    starts-hidden: true;
    keyboard-focus: KeyboardFocus.exclusive;
    forward-focus: keys;
    background: #303030;
    width: 280px;
    height: 100px;

    // a key or click meant for another window can land here as it maps
    armed := Armed { }

    // the second press, within four seconds
    property <bool> pressed-once;
    Timer {
        interval: 4s;
        running: root.pressed-once;
        triggered => { root.pressed-once = false; }
    }
    callback hidden();
    hidden => { root.pressed-once = false; }

    function power-off() {
        if !armed.armed { return; }
        if !root.pressed-once {
            root.pressed-once = true;
            return;
        }
        Shell.hide("confirm");
        Session.perform(SessionActionKind.power-off);
    }

    keys := FocusScope {
        key-pressed(event) => {
            if event.text == Key.Return && !event.repeat {
                root.power-off();
                return accept;
            }
            reject
        }
        Text {
            text: root.pressed-once ? @tr("press Return again to power off") : @tr("power off?");
            color: white;
        }
        TouchArea { clicked => { root.power-off(); } }
    }
}
```

- **`Armed`** says when the window may act: `armed` is false while the window is hidden and for `delay` (500 ms) after its first frame is on screen. A window that takes the keyboard when it appears can receive a key or click meant for the window the user was in; acting only `if armed.armed` drops it.
- **Held keys.** Act on `!event.repeat` too: a key held down repeats into a window that arms under it.
- **A new request disarms again.** Set `key` to the id of the request the dialog shows: `Armed { key: Polkit.request.id; }`.
- **The second press** is state plus a `Timer` that runs only while the first press waits, so nothing wakes at rest. Reset it in `hidden()`.
- **`Armed` has no size:** place it outside layouts.
- **Only what the dialog ignores is dropped**, it shows what it asks. The screen-share chooser's consent is the same pattern ([a screen-share chooser](screen-share-chooser.md)).

Reference: [`Armed`](../reference/library/Armed.md).
