//! The sway service: outputs, workspaces, the windows in most-recently-used order, commands, and
//! the keybindings meant for the shell, from sway's IPC socket.
//!
//! [`Sway`] is an actor on atria-core's runtime. It publishes one [`SwayState`], which two
//! globals of the `@atria` library show: `Sway` ([`SwayView`]: the outputs, the scratchpad and the
//! binding mode; `ui/sway.slint` is generated from it) and `Compositor`, which holds the windows
//! and workspaces (the shape of the `atria-compositor` crate), so a window's focus or title
//! change wakes only that one. The IPC client is this crate's own, on tokio, with no extra
//! threads. sway's reply types stay private: the state is plain data.
//!
//! # Notes
//!
//! - **IPC client:** the crate's own, on tokio: swayipc-async runs on async-io, which starts its
//!   own reactor thread. The framing is the magic `i3-ipc`, the payload's length and type as u32 in
//!   the host's byte order, and JSON; events have the type's high bit set. One connection for
//!   requests, one subscribed to `window`, `workspace`, `output`, `mode`, `binding`, `input`,
//!   `shutdown`. The socket path is given in the config ([`SwayConfig::system`] reads
//!   `$SWAYSOCK`), so tests can't reach the live sway.
//! - **State** from `get_tree`, `get_workspaces`, `get_outputs`, `get_binding_state`,
//!   `get_inputs`, published as one snapshot. Subscribe before the first read, so no change in
//!   between is missed. A `window` or `binding` event makes the tree stale (a binding such as
//!   `layout tabbed` or a resize changes it without a `window` event, and so does a raw command
//!   run with `Sway.run`); `workspace` and `output` events make the tree, workspaces, and outputs
//!   stale; a `mode` event makes the binding state stale (its name is read again, not taken from
//!   the event); an `input` event (a layout changed, a keyboard came or went) makes the inputs
//!   stale. Events that arrived together are applied first and read once.
//! - **Focus after a close:** the window that was most recent on its workspace closing leaves
//!   the focus on the workspace when a layer surface held the keyboard; the service focuses the
//!   next most recent window then, and only when that workspace is the focused one, so a window
//!   that closes elsewhere doesn't pull the user over.
//! - **Window geometry** is each window's rectangle in logical pixels relative to its workspace's
//!   origin, unclamped (floating and fullscreen windows can reach beyond the workspace). The
//!   workspace's rectangle comes from the same tree. `visible` is false for all but the front
//!   tab of a tabbed or stacked container and for every window a fullscreen window or container
//!   hides; floating windows are drawn above the tabs. `z` is the window's place in the
//!   workspace's stacking order: tiled windows in tree order, then floating ones as sway stacks
//!   them. A config draws its own miniature from these.
//! - **Tab groups:** a pane and a window carry a group, the id of their outermost tabbed or stacked
//!   container, or the window's own id. A window hidden behind a tab highlights the panes with its
//!   group, which is one comparison in Slint.
//! - **Scratchpad:** the workspace `__i3_scratch` isn't a workspace; its windows are the hidden
//!   part of the scratchpad list, followed by the windows a `scratchpad show` brought out (their
//!   `scratchpad_state` isn't `none`). Shown ones stay in the window list too.
//! - **Outputs:** non-desktop ones (VR headsets) are left out; sway's `transform` becomes a
//!   rotation and a flip; `power` falls back to `dpms` before sway 1.9. Configuring outputs is
//!   `Sway.run` with sway's `output` commands: sway's config holds the layout, nothing is
//!   persisted.
//! - **Binding mode:** sway calls the mode outside any other `default`; the state calls it empty.
//! - **Bindings:** `bindsym … nop atria <rest>` sends `<rest>` (`call switcher-next`) in order to
//!   the runtime's requests, without spawning a process; sway does nothing for `nop`. Other
//!   bindings are ignored. The service runs whenever the session is sway's, since the runtime
//!   needs the focused output, so no config has to import a global for its bindings to work. On a
//!   Hyprland session the service has the `Sway` global alone, runs while a window references it,
//!   and is unavailable (not configured) without a socket. The CLI works on any compositor.
//! - **Workspace front:** `Workspace.front` is the window that gets the focus when the workspace
//!   is shown: the first id of each `focus` list followed down from the workspace node; none for
//!   an empty workspace.
//! - **Compositor:** a window is known by its `foreign_toplevel_identifier` (sway 1.11 and later),
//!   the id `Toplevel.id` has too, else by `sway:<container id>`; a workspace by its name. `Focus`
//!   finds the container of an identifier in the latest tree (`[con_id=N] focus`);
//!   `ActivateWorkspace` is `workspace "NAME"`, in the quote the name doesn't contain (sway keeps
//!   what is between quotes as it is, so a quote can't be escaped into a name), so a name can't
//!   start another command; one with both quotes, or a backslash at its end, can't be activated.
//!   Windows hidden in the scratchpad aren't on `Compositor`, those a `scratchpad show` brought
//!   out are.
//! - **Window actions:** `MoveToWorkspace` is `[con_id=N] move container to workspace "NAME"`
//!   (quoted as `ActivateWorkspace` is; the focus stays), `SetFloating` is `[con_id=N] floating
//!   enable|disable` and `SetFullscreen` `[con_id=N] fullscreen enable|disable`: states, not
//!   toggles, so a repeated callback changes nothing.
//! - **Keyboard layouts** come from `get_inputs`, read at the start and again on an `input` event
//!   (nothing is polled, no thread). The list is that of the keyboard with the most layouts, the
//!   first of them on a tie: a user's keyboard has several, while a virtual one (a remapper, an
//!   on-screen keyboard) has one and can come first in sway's list. `xkb_active_layout_index` of
//!   it is the active one, `None` when sway reports -1. Sway names a layout only by xkb's
//!   description (`English (US)`), so the id (`us`, `de(nodeadkeys)`) comes from the xkb registry
//!   (`evdev.xml` and `evdev.extras.xml`, read once off the runtime, see
//!   [`atria_compositor::xkb::Registry`]); a description it doesn't list is its own id.
//!   `SetKeyboardLayout` finds the id's index in that list and sends `input type:keyboard
//!   xkb_switch_layout N`, which sets every keyboard alike, as the usual `input type:keyboard
//!   xkb_layout` configuration gives them all the same layouts. A virtual keyboard of the
//!   `zwp_virtual_keyboard_v1` protocol keeps the keymap its client uploaded, and sway sends no
//!   `input` event when one appears (it does when one goes).
//! - **Commands** are absolute: focus by container id (`[con_id=N] focus`), a raw command, or
//!   `Refresh`, which reads the tree, workspaces and outputs again because sway sends no event when
//!   a layer surface's exclusive zone changes the workspace rects; the runtime sends it itself
//!   when the zone of one of the shell's own windows takes effect. A command sway refuses is
//!   logged and doesn't end the run.
//! - **Recovery:** a missing socket and sway's `shutdown` event are unavailable;
//!   the service watches the socket's directory with inotify and starts again once the socket
//!   exists; a directory that is missing is retried after a backoff. Every other failure is a retry, connecting included: a socket that exists has no event
//!   to wait for, whether its backlog is full for a moment (`EAGAIN`; sway accepts from its event
//!   loop), it's bound but not listening yet, or a crashed sway left it behind, which costs a
//!   connection attempt per backoff. A broken connection or a malformed reply is a retry too. A
//!   new sway usually gets a new socket path (its pid is in the name), but keeps the path when
//!   `SWAYSOCK` names one that doesn't exist yet.

mod compositor;
mod error;
mod history;
mod ipc;
mod reply;
mod service;
mod state;
mod tree;
mod view;

pub use error::Error;
pub use service::{Sway, SwayConfig};
pub use state::Scratchpad;
pub use view::{Refresh, Run, SwayMode, SwayOutput, SwayState, SwayView, SwayWindow, ZonesApplied};
