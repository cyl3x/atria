# A window that opens on a tab

One window with several faces, and windows that exclude each other.

```slint
import { ExclusiveZone, LayerWindow, Shell, Surface } from "@atria/lib.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: #202020;

    HorizontalLayout {
        padding: 6pt;
        spacing: 12pt;
        Text { text: @tr("sound"); color: white; TouchArea { clicked => { Shell.show-with("settings", "sound"); } } }
        Text { text: @tr("network"); color: white; TouchArea { clicked => { Shell.show-with("settings", "network"); } } }
    }
}

export component Settings inherits LayerWindow {
    namespace: "settings";
    starts-hidden: true;
    group: "panels";
    escape-hides: true;
    width: 280px;
    height: 160px;
    background: #303030;

    // set before `shown()` and the first frame, kept while the window is hidden
    property <string> tab: Surface.argument == "" ? "sound" : Surface.argument;

    Text { text: root.tab; color: white; }
}

export component Calendar inherits LayerWindow {
    namespace: "calendar";
    starts-hidden: true;
    // showing the settings hides this, and the other way round
    group: "panels";
    width: 200px;
    height: 160px;
    background: #303030;
    Text { text: @tr("calendar"); color: white; }
}
```

- **The argument.** `Shell.show-with(namespace, argument)` and `atria msg show NAMESPACE ARGUMENT` hand the window a text as `Surface.argument`, kept while the window is hidden (so a fade-out still shows the same tab); a second show changes it in place, so a second button switches the tab ([the rules](../window-behaviour.md#arguments-groups-and-windows-without-a-surface)).
- **`group`** hides the other shown windows of the group when one is shown, so the settings and the calendar are never open together.
- **Per output.** `atria msg show NAMESPACE ARGUMENT --output DP-1` and `Shell.show-on` reach one instance of a `per-output` window.

Reference: [`Surface`](../reference/library/Surface.md), [`Shell`](../reference/library/Shell.md); see also [a panel the bar opens](panel-window.md).
