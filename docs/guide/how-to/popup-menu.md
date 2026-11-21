# A dropdown and a context menu

A `PopupWindow` for a menu under a bar's button, and for a menu where the pointer is.

```slint
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: #202020;

    property <length> menu-x;
    property <length> menu-y;

    HorizontalLayout {
        padding: 6pt;
        spacing: 6pt;
        // a dropdown under its button
        button := Rectangle {
            width: 60pt;
            Text { text: @tr("menu"); color: white; }
            TouchArea { clicked => { dropdown.show(); } }
            dropdown := PopupWindow {
                x: 0;
                y: parent.height + 3px;
                width: 160px;
                height: 80px;
                close-policy: close-on-click;
                Rectangle {
                    background: #303030;
                    border-radius: 6pt;
                    Text { text: @tr("an entry"); color: white; }
                }
            }
        }
        Rectangle { horizontal-stretch: 1; }
    }

    // a menu where the right button went down
    TouchArea {
        pointer-event(event) => {
            if event.button == PointerEventButton.right && event.kind == PointerEventKind.down {
                root.menu-x = self.mouse-x;
                root.menu-y = self.mouse-y;
                context.show();
            }
        }
    }
    context := PopupWindow {
        x: root.menu-x;
        y: root.menu-y;
        width: 140px;
        height: 60px;
        Rectangle {
            background: #303030;
            border-radius: 6pt;
            Text { text: @tr("context menu"); color: white; }
        }
    }
}
```

- **A popup is a surface of its own.** It is an `xdg_popup` of the window, so it reaches out of a bar that is thirty pixels high, and the compositor keeps it on the output: one that would leave it slides back.
- **Position** is relative to the element it is declared in: `y: parent.height + 3px` is just below it, `y: -self.height` above it. For the pointer, store `mouse-x` and `mouse-y` before `show()`.
- **`close-policy`**: `close-on-click` (the default) closes on any click, `close-on-click-outside` for a popup with controls, `no-auto-close` until `close()`. A popup closes on Escape when nothing inside it has the focus.
- **Keyboard.** A bar takes keys with `keyboard-focus: KeyboardFocus.on-click`, and then they go to the popup open over it. See [a window that takes keys](keyboard-focus.md).
- **Cost.** A popup is built each time it opens, and what it reads counts while it is open and stops when it closes. Content that costs something, such as a list, or a menu on screen all day, belongs in a window of its own that starts hidden ([a panel the bar opens](panel-window.md)).
- **The pointer** stays over the window while it is on one of its popups: `Surface.pointer-over` does not turn false when the pointer moves from a bar into its menu.

Reference: [`Surface`](../reference/library/Surface.md), [`LayerWindow`](../reference/library/LayerWindow.md); see also [tray](tray.md) for a menu that a service provides.
