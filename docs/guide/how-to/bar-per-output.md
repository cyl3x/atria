# A bar on every output

A bar on each output, with a panel that opens on the output of the bar that was clicked.

```slint
import { ExclusiveZone, LayerWindow, Screen, Shell } from "@atria/lib.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: #202020;

    HorizontalLayout {
        padding: 6pt;
        spacing: 6pt;
        Text { text: Screen.name; color: white; vertical-alignment: center; }
        Rectangle {
            horizontal-stretch: 1;
        }
        Text { text: @tr("panel"); color: white; vertical-alignment: center; }
    }
    TouchArea {
        // the panel opens on the output of the bar that was clicked
        clicked => { Shell.toggle-on("panel", Screen.name); }
    }
}

export component Panel inherits LayerWindow {
    namespace: "panel";
    per-output: true;
    starts-hidden: true;
    anchors: { top: true, right: true };
    margins: { top: 36px, right: 6px };
    background: #303030;
    width: 240px;
    height: 160px;
    Text { text: @tr("panel on {}", Screen.name); color: white; }
}
```

- **One window per output.** `per-output: true` creates one instance on every output, each with its own `Screen` ([`LayerWindow`](../reference/library/LayerWindow.md) has the rest).
- **Chosen outputs.** With `per-output`, `output: "DP-1"` puts the one window on that output only, and a name that does not exist keeps it hidden until the output appears. It is read when the window is created: bind it to a setting and reload to change it.
- **Reserved space.** `ExclusiveZone.auto` keeps other windows out of the bar's own depth along its edge.
- **Showing on one output.** `Shell.toggle-on(namespace, output)`, `Shell.show-on` and `Shell.hide-on` act on one instance; `Shell.toggle(namespace)` and the others without `-on` act on all of them. A window acts on itself with `Surface.show()`, `Surface.hide()` and `Surface.toggle()`.
- **Per-window state.** Each instance has its own copy of the config's globals. What the bars share lives in [`State`](shared-state.md).
- **A window per output costs memory** ([lists and memory](../performance/lists-and-memory.md#windows)).

Reference: [`LayerWindow`](../reference/library/LayerWindow.md), [`Screen`](../reference/library/Screen.md), [`Shell`](../reference/library/Shell.md); see also [windows](../concepts.md#windows) and [windows in detail](../window-behaviour.md).
