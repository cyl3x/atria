# Compositors

`Compositor` is the one global for windows and workspaces: windows with their workspace, their place and the focus order, the workspaces, and focusing a window or switching a workspace, in one shape on every compositor with `wlr-layer-shell`. Sway, Hyprland and niri back it with their own IPC, which knows which window is on which workspace and where it is; any other compositor backs it with Wayland protocols, which say less. Everything else the shell uses is Wayland protocols, which any compositor with them gives ([Wayland platform](../development/wayland-platform.md) lists what each one needs). The platform itself needs `wlr-layer-shell`.

| Compositor | `Compositor` | Window ids | Keys without a process | Its own global |
|---|---|---|---|---|
| sway | 1.11 and later; an earlier sway sends no identifier, so ids are `sway:<number>` and are not in `Capture.windows` | the `ext-foreign-toplevel-list` identifier, equal to `CaptureWindow.id` | `bindsym … nop atria …` | `Sway` (scratchpad, binding mode, `run`) |
| Hyprland | **alpha:** 0.54 and later; an earlier version is `not-supported` | the same identifier (`stableId`) | the `event` dispatcher ([a key binding](how-to/key-binding.md)) | `Hyprland` (submap, special workspaces, `dispatch`) |
| niri | **alpha:** 25.08 and later; an earlier version is `not-supported` | `niri:<number>`: niri's IPC has no identifier, so ids are not in `Capture.windows` | `spawn "atria" "msg" …` ([a key binding](how-to/key-binding.md)) | `Niri` (overview, `action`) |
| any other | the protocols: windows from `ext-foreign-toplevel-list` and `wlr-foreign-toplevel-management`, workspaces from `ext-workspace`; no workspace of a window, no geometry, no keyboard layouts | the `ext-foreign-toplevel-list` identifier; `wlr-N`, made up and changing when the windows are bound again, where only `wlr-foreign-toplevel-management` lists windows | `atria msg call …` from the compositor's own binding | |

- **Which backend runs** is decided from the environment when the shell starts: `HYPRLAND_INSTANCE_SIGNATURE` (set by Hyprland for its children) first, then `NIRI_SOCKET`, then `SWAYSOCK`, then the protocols. A variable that names an instance nobody runs is skipped, `SWAYSOCK` as the others. The choice is made when the shell is built from the configs registered by then.
- **What a sway version lacks is not an error.** A global whose protocol is missing has the `availability` `not-supported` (`msg stats` says `not supported`). sway 1.11 captures outputs but not single windows, so `Capture.windows` is empty there; sway 1.12 has both.
- **On Hyprland a workspace's `id`** is its number as text, or `name:` and its name for a workspace that has only a name; pass it back to `Compositor.activate-workspace` as it is. A number no workspace has yet is made by showing it or moving a window to it, as on sway; a `name:` id must be one Hyprland lists. A shown special workspace's windows are listed on the workspace its monitor shows, above the others. `z` and the order of a workspace's windows are approximations there, since Hyprland exposes no stacking.
- **On niri a window's `x` and `y`** are its place in the workspace view, which niri 26.04 gives only for floating windows. A tiled window has its size, `x` and `y` 0 and `visible` false, so a miniature leaves it out instead of drawing it in the wrong place; a niri that gives the position of tiled windows needs no change. `fullscreen` is always false (the IPC doesn't say), `set-fullscreen` does nothing, and a workspace's area is its output's size. A workspace's `id` is niri's id as text, which stays when the workspaces are reordered.
- **A restarted lock needs `misc:allow_session_lock_restore = true`.** Without it Hyprland refuses a new lock after the locking client died, and the session stays on its red screen until a TTY. The shell's log names the option when Hyprland refuses a lock.
- **Keys without a process:** the key hand-off on sway (`nop`) and on Hyprland (the `event` dispatcher) is in [a key that opens a window or acts](how-to/key-binding.md).
- **A compositor without an IPC backend** gets `Compositor` from the protocols. Windows have `id`, `app-id`, `title`, `output`, `focused`, `fullscreen` and `minimized`; `workspace-id` is empty and `has-workspace-index` false, since no protocol says which workspace a window is on, and the geometry is 0, `visible` false, `windows-of` and `front-of` empty. Workspaces come from `ext-workspace` with `focused` for the active one on the focused window's output (none while no window is focused); a hidden one is left out, `number` is the first coordinate `ext-workspace` gives it (which may count from 0), `output` is the first output of its group, and the area is its whole output. A window's `output` is the first output it entered and `own` is always false. A window action works with no window reading the lists: the protocol is bound until the target is known. `activate`, `close`, `set-fullscreen`, `set-minimized` and `activate-workspace` act; `move-to-workspace`, `set-floating` and `set-keyboard-layout` do nothing. `Compositor.availability` is `not-supported` while the compositor has neither window protocol. `minimized` is false and `set-minimized` does nothing on sway, Hyprland and niri, which have no minimize.
- **Sharing a window** needs the protocol identifier, which niri's IPC and sway before 1.11 don't give: a screen-share chooser lists `Capture.windows` ([a screen-share chooser](how-to/screen-share-chooser.md)). Window tiles also need the compositor to capture windows (`Capture.windows-supported`); niri 26.04 can't, so its chooser offers outputs only.

## The `Hyprland` global

The global for what only Hyprland has. It compiles on every session; on sway its `availability` is `not-configured`, as `Sway`'s is on Hyprland.

- **`dispatch(command)`** runs a dispatcher as written in the language `Hyprland.language` says.
- **`run(request)`** sends a request as `hyprctl` does (`keyword general:gaps_out 0`, `reload`, a `[[BATCH]]`); `dispatch(x)` is `run("dispatch x")`.
- **`submap`** is the submap the keyboard is in; empty in the default one.
- **`special-workspaces`** lists the special workspaces that have windows, shown or hidden, and one that is shown without windows. `set-special-shown(special-workspace-id, shown)` toggles only when the workspace is not as wanted, and `move-to-special(window-id, special-workspace-id)` moves a window to one.
- **A name** with a control character, an empty one, and for hyprlang one with a comma or spaces at its end are refused with a `warn` line.

## The `Niri` global

The global for what only niri has. It compiles on every session; elsewhere its `availability` is `not-configured`.

- **`overview-open`** is whether the overview is open; `set-overview-open(open)` opens or closes it.
- **`action(json)`** runs a niri action given as the JSON niri's IPC takes (`niri msg action` takes names, not JSON): one object whose key is the action, such as `{"FocusWindowPrevious": {}}`. Text that isn't one object, and an action niri refuses, are logged.
- **Keys:** a niri binding can only start a process, so it runs `atria msg` ([a key binding](how-to/key-binding.md)).

Another compositor with layer shell shows the windows of a config; it has no workspaces or window list through `Compositor`, and its own bindings call `atria msg` from a process.
