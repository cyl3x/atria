# A keyboard layout indicator

The active layout, shown only when there is a choice, and a click to the next.

```slint
import { ClickArea, LayerWindow, Lists } from "@atria/lib.slint";
import { Compositor } from "@atria/compositor.slint";

export component LayoutChip inherits LayerWindow {
    namespace: "layout";
    anchors: { top: true, right: true };
    background: #202020;

    // the layout after the active one, by id: the active row's position comes from `Lists`
    property <int> active: Lists.find-compositor-keyboard-layout(Compositor.keyboard-layouts, [Lists.equals("id", Compositor.keyboard-layout.id)]);
    property <string> next: Compositor.keyboard-layouts.length == 0 ? "" : Compositor.keyboard-layouts[mod(root.active + 1, Compositor.keyboard-layouts.length)].id;

    // worth showing only when there is a choice
    if Compositor.keyboard-layouts.length > 1 && Compositor.has-keyboard-layout: Rectangle {
        width: 60px;
        Text { text: Compositor.keyboard-layout.name; color: white; }
        ClickArea {
            // to the next layout, wrapping around
            clicked => { Compositor.set-keyboard-layout(root.next); }
        }
    }
}
```

- **`Compositor.keyboard-layouts`** lists the layouts in the order of the keyboard's configuration, empty while the compositor reports none; each has an `id` (the xkb layout, `de` or `us(intl)`, the same on every compositor) and a human `name`. A switcher is worth showing only while there is more than one.
- **`Compositor.keyboard-layout`** is the active one, meaningful while `Compositor.has-keyboard-layout`.
- **`Compositor.set-keyboard-layout(layout-id)`** switches every keyboard; an id that is not in the list is ignored.
- **The next layout** is a position from [`Lists.find-compositor-keyboard-layout`](../lists.md) with a modulo, computed in a binding.
- **The layout of an on-screen keyboard** is a setting of the config ([settings](theme.md)).
- **`Keyboard.caps-lock` and `num-lock`** are the lock keys' state: right in every window when the shell can read the keyboards' event devices (the `input` group), otherwise only in a window that has had the keyboard ([`Keyboard`](../reference/library/Keyboard.md)).

Reference: [`Compositor`](../reference/library/Compositor.md).
