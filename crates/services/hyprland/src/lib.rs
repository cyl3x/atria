//! The Hyprland service: the `Compositor` global's windows on workspaces with their geometry, the
//! focus order, and focusing a window or switching a workspace by an id the shell knows, from
//! Hyprland's IPC sockets.
//!
//! [`Hyprland`] is an actor on atria-core's runtime. It publishes one [`HyprlandState`], which two
//! globals of the `@atria` library show: `Hyprland` ([`HyprlandView`]: the dispatcher language,
//! the submap and the special workspaces; `ui/hyprland.slint` is generated from it) and
//! `Compositor`, which holds the `atria-compositor` crate's plain data
//! ([`CompositorState`](atria_compositor::CompositorState)); Hyprland's JSON types stay private.
//! The runtime registers it as the service of `Compositor` where the session is Hyprland's, and
//! with the `Hyprland` global alone otherwise (sway's service mirrors that).
//!
//! # Notes
//!
//! - **Versions:** 0.54 and later, the first with `stableId` in `j/clients`. An older Hyprland is
//!   unavailable with the reason `not supported`. The JSON of 0.54 to 0.56 and of 0.57
//!   differs only in the workspace objects (0.57 adds `address` and `type` and drops the ids of
//!   named workspaces), and both are read. `dispatch` takes dispatcher strings in 0.54, and Lua
//!   (`hl.dsp.focus({ window = "address:0x…" })`) in 0.57, which has no other config; 0.55 and
//!   0.56 take either, by the language the config is written in, which `j/status` reports.
//! - **Sockets:** `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock` takes one
//!   request per connection (`j/clients`, `dispatch …`), and `.socket2.sock` streams
//!   `NAME>>DATA` lines. The service keeps one connection to the second and opens one to the first
//!   for each read or command, on tokio (no thread of its own). The variable is set by Hyprland for
//!   its children only, which is why the session is recognised by it. A signature whose instance
//!   is gone doesn't count, since a user manager that outlives a Hyprland session keeps the
//!   variable ([`Sockets::from_environment`]).
//! - **State:** `j/clients`, `j/workspaces` and `j/monitors`, read again on every event that can
//!   change them (`openwindow`, `activewindowv2`, `workspacev2`, `fullscreen`, `openlayer`, …),
//!   all of the events that arrived together at once, and projected to
//!   [`CompositorState`](atria_compositor::CompositorState), which wakes nobody while it is equal.
//!   Nothing is polled. Hyprland sends no event when a window is resized by its
//!   dispatchers or the mouse, so a size that only changed that way shows with the next event.
//! - **Window ids:** `stableId`, which is the window's `ext-foreign-toplevel-list` identifier
//!   (lowercase hexadecimal), so `Compositor.windows` and `Toplevels` meet by id. The address
//!   (the pointer `j/clients` names a window by) is kept for `dispatch`.
//! - **Workspace ids:** a numbered workspace's number as text, and a workspace with a name only
//!   `name:` and its name, which is what `dispatch` selects it by. Special workspaces aren't
//!   workspaces here: while one is shown on a monitor, its windows are listed on the workspace the
//!   monitor shows (the way sway's shown scratchpad windows are), above its other windows.
//! - **Geometry:** relative to the workspace's area, the monitor's logical rectangle (the physical
//!   size over the scale, width and height swapped for a transform of 90° or 270°) less its
//!   reserved edges. `visible` is false for a window on a workspace no monitor shows, a background
//!   tab of a group, and any window but the fullscreen one on a workspace with a fullscreen window
//!   (maximised doesn't count). `z` is an approximation, as Hyprland exposes no stacking: tiled
//!   windows by position, then floating ones by focus with the most recent on top.
//!   A workspace's `windows` is ours too: tiled ones by position (top, then left), then floating
//!   ones likewise, then those of a shown special workspace.
//! - **Urgency:** Hyprland has no urgent flag in any reply, only the `urgent` event. The service
//!   keeps the set of urgent windows, the one state it keeps instead of reading it again; a window
//!   leaves it when it gets the focus or closes.
//! - **Bindings:** `bind = SUPER, Tab, event, atria call switcher-next` (hyprlang) or
//!   `hl.bind("SUPER + Tab", hl.dsp.event("atria call switcher-next"))` (Lua) makes Hyprland
//!   send `custom>>atria call switcher-next`; the service sends `call switcher-next` to the
//!   runtime's requests, without a process. Other `custom` events are ignored. The
//!   CLI works on any compositor.
//! - **Commands** are absolute: a window by its address, a workspace by number or name, looked
//!   up in the latest state; a target that isn't listed does nothing (a debug line), except a
//!   workspace number, which Hyprland makes when it is shown or moved to. The text of a request is
//!   built from what Hyprland reported, never from the config's (a number is parsed, not copied):
//!   a workspace name is
//!   written into a Lua string with its quotes and backslashes escaped, and a name with a control
//!   character (or, for a dispatcher, spaces at its end) is refused.
//! - **Window actions:** `MoveToWorkspace` moves a window without following it (Lua
//!   `hl.dsp.window.move({ workspace = …, follow = false, window = "address:0x…" })`, hyprlang
//!   `movetoworkspacesilent WS,address:0x…`), `SetFloating` is `hl.dsp.window.float({ action =
//!   "enable"|"disable", … })` or `setfloating`/`settiled address:0x…`, and `SetFullscreen` is
//!   `hl.dsp.window.fullscreen({ mode = "fullscreen", action = "set"|"unset", … })`. hyprlang's
//!   `fullscreen 0 set|unset` acts on the focused window only, so that form focuses the window
//!   first (two requests). The Lua forms are checked against a real Hyprland 0.57.1 (the runtime's
//!   `tests/e2e/hyprland.rs`); the hyprlang ones are the long-standing dispatchers. A workspace for
//!   a dispatcher can't hold a comma (it separates the window): such a name is refused.
//! - **Keyboard layouts:** `j/devices` is read at the start and again on `activelayout` and
//!   `configreloaded` events, and nothing else reads it. The shown keyboard is the one Hyprland
//!   marks `main`, else the first with layouts; its layouts are the codes of its `layout`
//!   (`us,de`), each with its `variant` in parentheses for the id (`de(nodeadkeys)`) and the xkb
//!   registry's description as the name
//!   ([`atria_compositor::xkb::Registry`]; the id where it has none).
//!   Hyprland reports the active layout only as the description xkb gave it (`active_keymap`:
//!   `German`), never by index, so the service learns the descriptions: the first one it sees is
//!   the first layout (a keyboard starts there), a switch it was asked for binds the next unknown
//!   description to its index, and with all but one learned the last is the remaining layout. Until
//!   then the index is unknown (`None`). `SetKeyboardLayout` finds the id's index;
//!   `switchxkblayout all N` switches every keyboard; it is a `hyprctl` command, not a
//!   dispatcher, so it is the same in either language.
//! - **Submap:** the `submap` request at the start, then the `submap>>NAME` events, which carry no
//!   state to read. Hyprland calls the default submap `default` in the reply and sends an empty
//!   name (a config says `reset`) in the event; the global shows it empty, so a submap a config
//!   names `default` or `reset` can't be told from it.
//! - **`Hyprland.dispatch`** sends `dispatch TEXT` with the config's text as it is (the config is
//!   the user's own, as for `Sway.run`), in the language the session takes: a reply that isn't
//!   `ok` is a `warn` line naming the request. The layout, and the windows while they are
//!   followed, are read again afterwards, since a dispatcher resizes or moves without an event.
//!   `refresh` does the same.
//! - **Special workspaces:** `special-workspaces` lists those that have windows (Hyprland drops an
//!   empty one) and the one a monitor shows, even without windows, by name without `special:`,
//!   `monitor` being the one that shows it. Their windows are read with `j/clients`, so a window
//!   that reads the property follows the windows like one that reads `Compositor.windows`.
//!   `set-special-shown` sends `hl.dsp.workspace.toggle_special("NAME")` or `togglespecialworkspace
//!   NAME` only when the workspace is not as wanted, `move-to-special` is `hl.dsp.window.move({
//!   workspace = "special:NAME", follow = false, window = … })` or `movetoworkspacesilent
//!   special:NAME,address:…`, the window found in the latest state by id (a hidden special
//!   workspace's windows too). The name is the config's, so it is escaped for Lua; an empty name
//!   (Hyprland reads it as its default special workspace) and one with a control character are
//!   refused, and for a dispatcher so are a comma and spaces at its end (`warn` line).
//! - **Recovery:** a missing socket is unavailable, resolved by an inotify watch on its
//!   directory, unless the instance's directory is gone: a signature names one instance, which
//!   doesn't come back; every other failure is a restart after a backoff, a request that isn't
//!   answered in 5 seconds included.

mod command;
mod error;
mod events;
mod ipc;
mod keyboard;
mod project;
mod reply;
mod service;
mod view;

pub use error::Error;
pub use ipc::Sockets;
pub use service::{Hyprland, HyprlandConfig};
pub use view::{
    Dispatch, HyprlandLanguage, HyprlandSpecialWorkspace, HyprlandState, HyprlandView,
    HyprlandWindow, MoveToSpecial, Refresh, SetSpecialShown,
};
