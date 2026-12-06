# Compositor

A global of the `@atria` library, declared in `compositor.slint`.

The windows on workspaces, on whichever compositor the session runs.

A window's place in its workspace is its `x`, `y`, `width` and `height` in logical pixels
relative to the workspace's origin (the workspace's `x` and `y` on its output), `visible` and
`z`. niri up to 26.04 gives a tiled window no position: its `x` and `y` are 0 and `visible` is
false. A miniature of a workspace is
`for window in Compositor.windows-of(ws.id): Rectangle { visible: window.visible; … }` with
`x: window.x / ws.width * parent.width` and `z: window.z`.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether a compositor answers; the rest is empty while none does. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `name` | `in` | `string` | The compositor serving the session, in lower case: `sway`, `hyprland` or `niri`. Empty where the compositor's own protocols serve it, which name no compositor. |
| `windows` | `in` | \[[`CompositorWindow`](CompositorWindow.md)\] | Most recently focused first: the focused window, then the one before it. Windows the compositor hides away (sway's scratchpad) are left out; one it shows is in. Rows keep their place by `id`.<br><br>Kept current only while a counting window reads it. |
| `workspaces` | `in` | \[[`CompositorWorkspace`](CompositorWorkspace.md)\] | The workspaces in the compositor's order. Rows keep their place by `id`.<br><br>Kept current only while a counting window reads it. |
| `keyboard-layouts` | `in` | \[[`CompositorKeyboardLayout`](CompositorKeyboardLayout.md)\] | The keyboard layouts in the order of the keyboard's configuration; empty while the compositor reports none. A switcher is worth showing only while it has more than one. Rows keep their place by `id`. |
| `has-keyboard-layout` | `in` | `bool` | Whether the compositor says which layout is active. |
| `keyboard-layout` | `in` | [`CompositorKeyboardLayout`](CompositorKeyboardLayout.md) | The active layout, a copy of its row of `keyboard-layouts`; meaningful while `has-keyboard-layout`. |

## Queries

| Signature | Description |
|---|---|
| `pure callback windows-of(workspace-id: string) -> [CompositorWindow]` | The windows of the workspace with this id in tree order, the tiled ones first; each is also in `Compositor.windows`. Empty for an id that isn't listed.<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state.<br><br>A counting window that calls this reads `windows` too. |
| `pure callback front-of(workspace-id: string) -> string` | The id of the window that gets the focus when switching to the workspace with this id, `Compositor.activate(Compositor.front-of(ws.id))`; empty while it has no window.<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state.<br><br>A counting window that calls this reads `windows` too. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback activate(window-id: string)` | command | Activates the window with this id: switches to its workspace and focuses it. |
| `callback close(window-id: string)` | command | Asks the window with this id to close, as its close button does: the application may keep it open to ask about unsaved work. An id that isn't listed is ignored. |
| `callback activate-workspace(workspace-id: string)` | command | Shows the workspace with this id on its output and focuses it. |
| `callback move-to-workspace(window-id: string, workspace-id: string)` | command | Moves the window with this id to the workspace with this id, without following it: the focus stays where it is. An id that isn't listed is ignored. |
| `callback set-floating(window-id: string, floating: bool)` | setter on `window-id` | Makes the window with this id float (`true`) or tile again (`false`). Absolute: a window that already is so stays. An id that isn't listed is ignored. |
| `callback set-fullscreen(window-id: string, fullscreen: bool)` | setter on `window-id` | Makes the window with this id fullscreen (`true`) or ends its fullscreen (`false`). Absolute: a window that already is so stays. An id that isn't listed is ignored, and so is every id on niri, which can only toggle. On Hyprland with a hyprlang config the window gets the focus first: its dispatcher acts on the focused window only. |
| `callback set-minimized(window-id: string, minimized: bool)` | setter on `window-id` | Minimizes the window with this id (`true`) or restores it (`false`). Absolute. Does nothing where the compositor has no minimize (sway, Hyprland and niri), and for an id that isn't listed. |
| `callback set-keyboard-layout(layout-id: string)` | setter | Switches every keyboard to the layout with this id. An id that isn't in `keyboard-layouts` is ignored. |

## Use

```slint
import { Compositor } from "@atria/compositor.slint";
```

Shown in `examples/features/compositor`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 4 more.

How-to: [A dock](../../how-to/dock.md), [A keyboard layout indicator](../../how-to/keyboard-layout.md), [A taskbar](../../how-to/window-list.md), [Workspaces with their front window](../../how-to/workspaces.md).
