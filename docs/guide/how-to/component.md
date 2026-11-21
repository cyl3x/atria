# A reusable control

A control with properties, a callback and `@children`, in a file of its own.

`shell.slint`:

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Button } from "widgets.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, left: true };
    background: #202020;

    HorizontalLayout {
        spacing: 6pt;
        Button {
            text: @tr("one");
            clicked => { debug("one"); }
        }
        Button {
            text: @tr("two");
            // children go where the component puts `@children`
            Text { text: "!"; color: white; }
        }
    }
}
```

`widgets.slint`:

```slint
// A button: the look is the config's, so every window builds from this one.
export component Button inherits Rectangle {
    in property <string> text;
    in property <bool> enabled: true;
    callback clicked();

    background: area.has-hover && root.enabled ? #505050 : #303030;
    border-radius: 6px;
    opacity: root.enabled ? 1 : 0.5;
    accessible-role: button;
    accessible-label: root.text;
    // the same action for a keyboard and a screen reader
    accessible-action-default => { if root.enabled { root.clicked(); } }

    HorizontalLayout {
        padding-left: 9pt;
        padding-right: 9pt;
        spacing: 3pt;
        Text { text: root.text; color: white; vertical-alignment: center; }
        @children
    }
    area := TouchArea {
        enabled: root.enabled;
        clicked => { root.clicked(); }
    }
}
```

- **A component** is `in` properties for what the user of it sets, callbacks for what it reports, and `@children` for what goes inside. Keep the look in one file that every window imports, so a change of style is one edit.
- **Accessibility.** `accessible-role`, `accessible-label` and `accessible-action-default` make a control reachable for a screen reader and for [key navigation](key-navigation.md), which acts on the default action.
- **Properties a window reads** (`Surface`, `Screen`) and the library's globals work in a component as in a window. A component is created per use, so one that queries a service per row costs per row.
- **Library elements** such as `ClickArea` and `SliderArea` have no style; a component of yours is where they get one. The library has no style of its own: no global reads a theme ([a theme](theme.md)).
- **Which names are exported:** a window component `shell.slint` exports is a window; components in other files, used by windows, are not exported.

Reference: [`ClickArea`](../reference/library/ClickArea.md), [`SliderArea`](../reference/library/SliderArea.md), [`Surface`](../reference/library/Surface.md), [`Screen`](../reference/library/Screen.md).
