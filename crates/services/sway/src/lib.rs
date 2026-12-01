//! The sway service: outputs, workspaces, the windows in most-recently-used order, commands, and
//! the keybindings meant for the shell, from sway's IPC socket.
//!
//! [`Sway`] publishes one [`SwayState`], which two globals of the `@atria` library show: `Sway`
//! ([`SwayView`]: the outputs, the scratchpad and the binding mode; `ui/sway.slint` is generated
//! from it) and `Compositor`, which holds the windows and workspaces (the shape of the
//! `atria-compositor` crate), so a window's focus or title change wakes only that one. sway's reply
//! types stay private: the state is plain data.
//!
//! # Notes
//!
//! - **IPC client:** the crate's own, on tokio: swayipc-async runs on async-io, which starts its
//!   own reactor thread. The socket path is given in the config ([`SwayConfig::system`] reads
//!   `$SWAYSOCK`), so tests can't reach the live sway.
//! - **State** from `get_tree`, `get_workspaces`, `get_outputs`, `get_binding_state` and
//!   `get_inputs`, published as one snapshot; the tree is followed only while a window reads
//!   the windows or the scratchpad, and otherwise read once for a command that names a window
//!   and once after a window closes. The service subscribes before the first read, so no change in
//!   between is missed. A `window` or `binding` event makes the tree stale (a binding such as
//!   `layout tabbed` or a resize changes it without a `window` event, and so does a raw command
//!   run with `Sway.run`), except that a title change is applied without a read;
//!   `workspace` and `output` events make the tree, workspaces and outputs stale; a `mode` event
//!   makes the binding state stale (its name is read again, not taken from the event); an `input`
//!   event (a layout changed, a keyboard came or went) makes the inputs stale. Events that arrived
//!   together are applied first and read once.
//! - **Focus after a close:** when the window that was most recent on its workspace closes while
//!   a layer surface holds the keyboard, sway leaves no window focused. The service then
//!   focuses the next most recent window, only if that workspace is the focused one, so a window
//!   that closes elsewhere doesn't pull the user over.
//! - **Window geometry** is relative to the workspace's origin and unclamped; the workspace's
//!   rectangle comes from the same tree. A config draws its own miniature from it.
//! - **Scratchpad:** the workspace `__i3_scratch` isn't a workspace; its windows are the hidden
//!   part of the scratchpad list, followed by the windows a `scratchpad show` brought out (their
//!   `scratchpad_state` isn't `none`). Shown ones stay in the window list too.
//! - **Outputs:** non-desktop ones (VR headsets) are left out; sway's `transform` becomes a
//!   rotation and a flip; `power` falls back to `dpms` before sway 1.9. Configuring outputs is
//!   `Sway.run` with sway's `output` commands: sway's config holds the layout, nothing is
//!   persisted.
//! - **Bindings:** `bindsym … nop atria <rest>` sends `<rest>` (`call switcher-next`) in order to
//!   the runtime's requests, without spawning a process; sway does nothing for `nop`. Other
//!   bindings are ignored. The service runs whenever the session is sway's, since the runtime
//!   needs the focused output, so no config has to import a global for its bindings to work. On a
//!   Hyprland session the service has the `Sway` global alone, runs while a window references it,
//!   and is unavailable (not configured) without a socket. The CLI works on any compositor.
//! - **Compositor:** a window is known by its `foreign_toplevel_identifier` (sway 1.11 and later),
//!   the id `CaptureWindow.id` has, else by `sway:<container id>`; a workspace by its name. The
//!   window actions are `[con_id=N] focus`, `kill`, `floating enable|disable`,
//!   `fullscreen enable|disable` and `move --no-auto-back-and-forth container to workspace
//!   "NAME"`; the container comes from the identifier in the latest tree. `ActivateWorkspace` is
//!   `workspace --no-auto-back-and-forth "NAME"`. The name goes in the quote it doesn't contain
//!   (sway keeps what is between quotes as it is, so a quote can't be escaped into a name), so a
//!   name can't start another command; a name with both quotes, a control character, or a
//!   `workspace` keyword (`next`, `number`, …) can't be activated or moved to. A command that names
//!   a window that is gone is dropped (a `sway:` id goes to sway, which refuses it). Windows hidden
//!   in the scratchpad aren't on `Compositor`, those a `scratchpad show` brought out are.
//! - **Keyboard layouts** come from `get_inputs`, read at the start and again on an `input`
//!   event. The list is that of the keyboard with the most layouts, the first of them on a tie:
//!   a user's keyboard has several, while a virtual one (a remapper, an on-screen keyboard) has
//!   one and can come first in sway's list. `xkb_active_layout_index` of it is the active one,
//!   `None` when sway reports -1. Sway names a layout only by xkb's description (`English (US)`),
//!   so the id (`us`, `de(nodeadkeys)`) comes from the xkb registry, see
//!   [`atria_compositor::xkb::Registry`]; a description it doesn't list is its own id.
//!   `SetKeyboardLayout` sends `input type:keyboard xkb_switch_layout N`, which sets every
//!   keyboard alike. A virtual keyboard of the `zwp_virtual_keyboard_v1` protocol keeps the keymap
//!   its client uploaded, and sway sends no `input` event when one appears (it does when one goes).
//! - **Commands** are absolute. `Refresh` reads the tree, workspaces and outputs again because
//!   sway sends no event when a layer surface's exclusive zone changes the workspace rects; the
//!   runtime sends it itself when the zone of one of the shell's own windows takes effect. A
//!   command sway refuses is logged and doesn't end the run.
//! - **Recovery:** a missing socket and sway's `shutdown` event are unavailable; the service
//!   watches the socket's directory with inotify and starts again once the socket exists; a
//!   directory that is missing is retried after a backoff. Every other failure is a retry,
//!   connecting included: a socket that exists has no event to wait for, whether its backlog is
//!   full for a moment (`EAGAIN`; sway accepts from its event loop), it's bound but not listening
//!   yet, or a crashed sway left it behind, which costs a connection attempt per backoff. A broken
//!   connection or a malformed reply is a retry too. A new sway usually gets a new socket path (its
//!   pid is in the name), but keeps the path when `SWAYSOCK` names one that doesn't exist yet.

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
pub use ipc::is_live;
pub use service::{Sway, SwayConfig};
pub use state::Scratchpad;
pub use view::{Refresh, Run, SwayMode, SwayOutput, SwayState, SwayView, SwayWindow, ZonesApplied};
