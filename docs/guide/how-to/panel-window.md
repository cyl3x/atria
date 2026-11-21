# A panel the bar opens

A window of its own that starts hidden, opens from the bar, takes the keyboard while shown, and closes on Escape.

```slint
import { ExclusiveZone, KeyboardFocus, Layer, LayerWindow, Shell, Surface } from "@atria/lib.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: #202020;

    Text { text: @tr("open the panel"); color: white; }
    TouchArea { clicked => { Shell.toggle("panel"); } }
}

export component Panel inherits LayerWindow {
    namespace: "panel";
    layer: Layer.overlay;
    anchors: { top: true, right: true };
    margins: { top: 36px, right: 6px };
    starts-hidden: true;
    escape-hides: true;
    keyboard-focus: KeyboardFocus.exclusive;
    linger: 150ms;
    background: transparent;
    width: 280px;
    height: 200px;

    Rectangle {
        opacity: Surface.visible ? 1 : 0;
        animate opacity { duration: root.linger; }
        background: #303030;
        border-radius: 9pt;
        Text { text: @tr("the panel"); color: white; }
    }
}
```

- **`starts-hidden: true`** creates the window hidden; a hidden window counts for nothing ([hidden windows](../window-behaviour.md#hidden-windows)).
- **Opening.** `Shell.toggle("panel")` from a click, `atria msg toggle panel` and `atria msg show panel` from outside, a [key binding](key-binding.md), or `shown-while` for a window that follows a condition ([a dialog](dialog.md)).
- **Closing.** `escape-hides: true` hides it on an Escape no element accepts. `keyboard-focus: KeyboardFocus.exclusive` gives it the keyboard while shown, `on-click` only after a click. To close on a click outside, use a `PopupWindow` ([a dropdown](popup-menu.md)).
- **Exclusive windows.** Windows with the same `group` hide each other when one is shown, so a menu and a panel are never open together.
- **On which output.** A window without `per-output` is on the output the compositor chooses; with it, `Shell.toggle-on` picks one ([a bar on every output](bar-per-output.md)).
- **Content that keeps state** between visits resets in [`hidden()`](window-lifecycle.md).

Reference: [`LayerWindow`](../reference/library/LayerWindow.md), [`Shell`](../reference/library/Shell.md).
