# Workspaces with their front window

The workspaces of each output, the focused one marked, and the icon of the window a click would focus.

```slint
import { ClickArea, LayerWindow, Screen } from "@atria/lib.slint";
import { Compositor } from "@atria/compositor.slint";
import { Icons } from "@atria/icons.slint";

export component WorkspaceStrip inherits LayerWindow {
    namespace: "workspaces";
    per-output: true;
    anchors: { top: true, left: true };
    background: #202020;

    HorizontalLayout {
        spacing: 3px;
        for ws in Compositor.workspaces: Rectangle {
            // this output's workspaces only
            visible: ws.output == Screen.name;
            width: ws.output == Screen.name ? 36px : 0px;
            height: 28px;
            background: ws.focused ? #83a598 : ws.visible ? #505050 : #303030;
            border-radius: 4px;
            // the icon of the window the workspace would focus
            Image {
                source: Icons.app-icon(Compositor.windows-of(ws.id).length > 0 ? Compositor.windows-of(ws.id)[0].app-id : "", 20px);
                width: 20px;
                height: 20px;
            }
            Text { text: ws.name; color: ws.urgent ? red : white; }
            ClickArea {
                clicked => { Compositor.activate-workspace(ws.id); }
            }
        }
    }
}
```

- **Which global.** `Compositor.workspaces` is one shape on every compositor with an IPC backend (sway, Hyprland, niri): `id`, `name`, `number` while `has-number`, `output`, `focused`, `visible` (shown on its output), `urgent`, and the area size. `Workspaces.workspaces` is the protocol's own (`ext-workspace-v1`): `id`, `name`, `output` while `has-output`, `active`, `urgent`, `hidden`; use it on a compositor with no `Compositor` backend.
- **Switching** is `Compositor.activate-workspace(workspace-id)` or `Workspaces.activate(workspace-id)`.
- **The windows of a workspace** are `Compositor.windows-of(workspace-id)`, in tree order with the tiled ones first, and `Compositor.front-of(workspace-id)` is the id of the window that gets the focus when switching to it (empty while it has none): `Compositor.activate(Compositor.front-of(ws.id))`. Both are queries answered at once from the service's latest state, and each reads `windows` too, so the compositor service follows the windows while the window counts.
- **Filtering by output** is a comparison of `output` with `Screen.name`; a short list can hide the other rows as above; for a long one iterate the indices [`Lists`](../lists.md) returns.
- **The icon** is `Icons.app-icon(app-id, size)`; the window's `app-id` is empty for a workspace without windows.
- **Moving a window** to a workspace is `Compositor.move-to-workspace(window-id, workspace-id)`.

Reference: [`Compositor`](../reference/library/Compositor.md), [`Workspaces`](../reference/library/Workspaces.md).
