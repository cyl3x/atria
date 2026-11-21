# A taskbar

This output's windows with their icons, focus on click, and what a window can be told to do.

```slint
import { ClickArea, LayerWindow, Lists, Screen } from "@atria/lib.slint";
import { Compositor } from "@atria/compositor.slint";
import { Icons } from "@atria/icons.slint";

export component Taskbar inherits LayerWindow {
    namespace: "taskbar";
    per-output: true;
    anchors: { bottom: true, left: true, right: true };
    background: #202020;
    height: 32px;

    // this output's windows, without the shell's own: indices into `Compositor.windows`
    property <[int]> windows: Lists.filter-compositor-window(Compositor.windows, [
        Lists.equals("output", Screen.name),
        Lists.equals("own", "false"),
    ]);

    HorizontalLayout {
        spacing: 3px;
        for index in root.windows: Rectangle {
            width: 140px;
            background: Compositor.windows[index].focused ? #83a598 : Compositor.windows[index].urgent ? #a04040 : #303030;
            HorizontalLayout {
                padding: 3px;
                spacing: 6px;
                Image { source: Icons.app-icon(Compositor.windows[index].app-id, 20px); width: 20px; }
                Text { text: Compositor.windows[index].title; color: white; overflow: elide; }
            }
            ClickArea {
                // left focuses, middle closes
                clicked-with(button) => {
                    if button == PointerEventButton.left { Compositor.activate(Compositor.windows[index].id); }
                    if button == PointerEventButton.middle { Compositor.close(Compositor.windows[index].id); }
                }
            }
        }
    }
}
```

- **`Compositor.windows`** is every window, most recently focused first, with `id`, `app-id`, `title`, `workspace-id`, `output`, `focused`, `urgent`, `floating`, `fullscreen`, `visible` (drawn, not behind the front tab of a tabbed or stacked group) and `own` (a window of the shell's own: filter it out with `Lists.equals("own", "false")`). Filter by output with [`Lists`](../lists.md): the call returns indices, so a `for` keeps the rows where they are.
- **Actions take the window id:** `activate(window-id)` switches to its workspace and focuses it, `close(window-id)` asks it to close as its close button does (the application may keep it open to ask), `set-floating(window-id, floating)`, `set-fullscreen(window-id, fullscreen)` and `move-to-workspace(window-id, workspace-id)`.
- **Other compositors.** `Toplevels.toplevels` is the protocol's list (`ext-foreign-toplevel-list` and `wlr-foreign-toplevel-management`): `id`, `app-id`, `title`, `output` while `has-output`, `activated`, `minimized`, `maximized`, `fullscreen` and `controllable`; `Toplevels.activate`, `close` and `set-minimized` act on it. It works wherever the protocol does, and carries no workspace.
- **Compositor-specific** data (sway's scratchpad, containers) is under the compositor's name: `Sway.scratchpad`, `Sway.run(command)`. A config that imports `Sway` is sway-specific ([compositors](../compositors.md)).
- **Cost.** The compositor backend follows the windows only while a window reads them or calls `windows-of` or `front-of`.

Reference: [`Compositor`](../reference/library/Compositor.md), [`Toplevels`](../reference/library/Toplevels.md).
