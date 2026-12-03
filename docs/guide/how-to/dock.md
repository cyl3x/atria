# A dock

Application icons along the bottom of every output, with a dot under the running ones, that slide in when the pointer reaches the edge.

```slint
import { Layer, LayerWindow, Lists, Surface } from "@atria/lib.slint";
import { ApplicationEntry, Applications } from "@atria/applications.slint";
import { Compositor } from "@atria/compositor.slint";
import { Icons } from "@atria/icons.slint";

export global Settings {
    in property <[string]> pinned: ["org.mozilla.firefox", "foot"];
}

component DockItem inherits Rectangle {
    in property <string> app-id;

    // `entry-for` looks one entry up: the list of applications is not read
    property <ApplicationEntry> entry: Applications.entry-for(root.app-id);
    // its windows, the most recently focused first
    property <[int]> windows: Lists.filter-compositor-window(Compositor.windows, [Lists.equals("app-id", root.app-id), Lists.equals("own", "false")]);

    width: 48px;
    height: 48px;
    // read here as well as in `clicked`, so the entry is looked up before the first click
    accessible-role: button;
    accessible-label: root.entry.name != "" ? root.entry.name : root.app-id;
    Image { source: Icons.app-icon(root.app-id, 32px); width: 32px; height: 32px; }
    if root.windows.length > 0: Rectangle {
        y: parent.height - 4px;
        width: 12px;
        height: 2px;
        background: white;
    }
    TouchArea {
        clicked => {
            if root.windows.length == 0 {
                Applications.launch(root.entry.id != "" ? root.entry.id : root.app-id + ".desktop", "");
            } else {
                Compositor.activate(Compositor.windows[root.windows[0]].id);
            }
        }
    }
}

export component Dock inherits LayerWindow {
    namespace: "dock";
    layer: Layer.top;
    per-output: true;
    anchors: { bottom: true };
    // hidden until the pointer reaches the bottom edge
    starts-hidden: true;
    reveal-edge: 4px;
    linger: 150ms;
    background: #202020;

    property <bool> over: Surface.pointer-over;
    changed over => {
        if !root.over { Surface.hide(); }
    }

    HorizontalLayout {
        padding: 6px;
        for app in Settings.pinned: DockItem { app-id: app; }
    }
}
```

- **Pinned applications** are a setting: `Settings.pinned` in the config, filled from `settings.toml` ([settings](theme.md)).
- **The icon** comes from `Icons.app-icon(app-id, size)`, for an application id. `Applications.entry-for(app-id)` looks one entry up for its name and id without reading the whole list.
- **Windows of an application** come from `Compositor.windows`, filtered with [`Lists`](../lists.md): `Lists.filter-compositor-window` returns indices, so the config keeps the rows where they are. `own` is true for the shell's own windows. `Compositor.activate(window-id)` focuses one.
- **Launching** is `Applications.launch(application-id, action-id)`; an empty action starts the application, an id from `entry.actions` starts one of its actions.
- **`reveal-edge`** shows a window that starts hidden when the pointer (or a finger) reaches a strip of that thickness along the window's edge, so the dock needs no window of its own to sense it. The edge is the one side the window is anchored to without its opposite. Hiding stays the config's: here when the pointer leaves, with `Surface.pointer-over`. [`reveal-edge-without-edge`](../lints.md#reveal-edge-without-edge) warns for a window with no such edge.
- **Per output.** A `per-output` dock has its own strip on every output where it is hidden, and shows on the output the pointer reached.
- **At rest** the dock costs its frame: no timer and no list is read.

Reference: [`Compositor`](../reference/library/Compositor.md), [`Applications`](../reference/library/Applications.md), [`Icons`](../reference/library/Icons.md).
