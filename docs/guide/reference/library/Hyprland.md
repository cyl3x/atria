# Hyprland

A global of the `@atria` library, declared in `hyprland.slint`.

What only Hyprland has: dispatchers, the submap, special workspaces. A config that imports
`Hyprland` is Hyprland-specific; windows and workspaces are `Compositor`'s.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches Hyprland; the rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `language` | `in` | [`HyprlandLanguage`](HyprlandLanguage.md) | The language `dispatch` takes. |
| `submap` | `in` | `string` | The submap the keyboard is in, such as `resize`; empty in the default one. |
| `special-workspaces` | `in` | \[[`HyprlandSpecialWorkspace`](HyprlandSpecialWorkspace.md)\] | The special workspaces that have windows or are shown, by `id`.<br><br>Kept current only while a counting window reads it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback dispatch(command: string)` | command | Runs a dispatcher as written, as `hyprctl dispatch` does, in `language`: `hl.dsp.exec_cmd("foot")` (Lua) or `exec foot` (hyprlang). |
| `callback run(request: string)` | command | Sends a request as `hyprctl` does, in `language`: `eval hl.config({ general = { gaps_out = 0 } })` (Lua) or `keyword general:gaps_out 0` (hyprlang); `reload`, or a `[[BATCH]]` of them. `dispatch(x)` is `run("dispatch " + x)`. |
| `callback set-special-shown(special-workspace-id: string, shown: bool)` | setter on `special-workspace-id` | Shows the special workspace `special-workspace-id` on the focused monitor, or hides it where it is shown; Hyprland makes it when it doesn't exist. Nothing happens when it is as wanted. |
| `callback move-to-special(window-id: string, special-workspace-id: string)` | command | Moves the window with this id to the special workspace `special-workspace-id`, without following it. |
| `callback refresh()` | command | Reads Hyprland's windows, workspaces and monitors again, for a change Hyprland sends no event for (a window a dispatcher or the mouse resized). |

## Use

```slint
import { Hyprland } from "@atria/hyprland.slint";
```

Shown in `examples/features/hyprland`.
