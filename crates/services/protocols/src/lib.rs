//! The Wayland protocols service: windows, workspaces, idle timeouts, outputs, the clipboard,
//! captures, gamma and text input on any compositor that has the protocols, next to the
//! compositor's own service.
//!
//! [`Protocols`] is one actor behind eight globals of the `@atria` library (`Outputs`,
//! `Toplevels`, `Workspaces`, `Gamma`, `Clipboard`, `Capture`, `Idle` and `InputMethod`), with a
//! Wayland connection of its own, never the UI thread's: its event queue is read on the services
//! runtime through an async descriptor, with no thread of its own. Wayland types stay private:
//! the states are plain data.
//!
//! - **Windows:** `ext-foreign-toplevel-list-v1` for the list and the identifiers, joined with
//!   `zwlr-foreign-toplevel-management-v1` for state and commands, most recently activated first.
//!   Where only the list exists, it is read-only.
//! - **Workspaces:** `ext-workspace-v1`, applied at each `done`, and activated by id.
//! - **Idle:** `ext-idle-notify-v1`, one notification per timeout asked about.
//! - **Capture:** `ext-image-copy-capture-v1` (`zwlr_screencopy_manager_v1` for outputs where it
//!   is missing): scaled previews of outputs and windows as the answers of asks, and a
//!   full-resolution still, saved as a PNG or put on the clipboard. Pixels stay in memory and go
//!   only where an action says.
//! - **Outputs:** `zwlr_output_manager_v1` for modes, enabled, scale, transform, position and
//!   adaptive sync, with `zxdg_output_manager_v1` for logical sizes. Changes are staged, then
//!   tested and applied as one transaction that is taken back unless confirmed in time.
//! - **Gamma:** `zwlr_gamma_control_v1`: a colour temperature and brightness per output or for all
//!   of them, for night light, held only while a tint is wanted. The compositor owns no table for
//!   a client that is gone, so leaving the control, a restart and a crash all put the outputs
//!   back to normal.
//! - **Clipboard:** `ext-data-control-v1` or `wlr-data-control`: the selection, a history, and
//!   setting text or an image.
//! - **Input method:** `zwp_input_method_v2` and `zwp_virtual_keyboard_v1`, for an on-screen
//!   keyboard, where the user allowed it.
//!
//! # What keeps a protocol bound
//!
//! The connection is made when the service starts and stays for the run; it reads the registry
//! and binds nothing. A protocol is bound, and its events followed, only while a counting window
//! reads, asks or places something its global feeds:
//!
//! | Protocol | Bound while |
//! |---|---|
//! | windows | `Toplevels.toplevels` is read, or a window is the target of a preview or still |
//! | workspaces | `Workspaces.workspaces` is read |
//! | idle | `Idle.idle-for` is called, one notification per timeout |
//! | outputs | `Outputs.heads` is read, or a change is staged or out: `set-…`, `test` and `apply` bind them until the changes are applied or discarded |
//! | clipboard | `Clipboard.selection` is read or a `ClipboardHistory` is placed; a selection set by the service is served until another client takes it |
//! | capture | `Capture.preview` or `Capture.preview-every` is called, `Capture.still` is read, or a still was captured |
//! | gamma | `Gamma.outputs` is read, a tint is set, or a `GammaLease` is placed |
//! | input method | an `InputMethodKeyboard` is placed, where the user allowed it |
//!
//! A compositor without a protocol isn't an error: that global's `available` is false, its
//! `availability` is `not-supported` and its lists are empty. The outputs are bound, for their names, only while windows, workspaces,
//! outputs, captures or gamma are bound, and the seat only for windows, idle, the clipboard and
//! the input method.
//!
//! # Notes
//!
//! - **What sway 1.12 advertises** (wlroots 0.20, as the headless session advertises them; name
//!   and version):
//!
//!   | Interface | Version | Used for |
//!   |---|---|---|
//!   | `ext_foreign_toplevel_list_v1` | 1 | `Toplevels`: the list and the identifiers |
//!   | `zwlr_foreign_toplevel_manager_v1` | 3 | `Toplevels`: state, `activate`, `close`, `set-minimized` |
//!   | `ext_workspace_manager_v1` | 1 | `Workspaces` |
//!   | `ext_idle_notifier_v1` | 2 | `Idle` (version 1's request is used) |
//!   | `zwlr_output_manager_v1` | 4 | `Outputs`: heads, modes, the configuration transaction |
//!   | `zxdg_output_manager_v1` | 3 | `Outputs`: logical sizes |
//!   | `ext_data_control_manager_v1` | 1 | `Clipboard` (`zwlr_data_control_manager_v1`, bound at version 1 to 2, only where the ext one is missing) |
//!   | `ext_image_copy_capture_manager_v1` | 1 | `Capture`: frames of a source into shared memory |
//!   | `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1` | 1 | `Capture`: the sources, an output or a window of the `Toplevels` list |
//!   | `zwlr_screencopy_manager_v1` | 3 | `Capture`: the fallback for outputs where the ext manager is missing |
//!   | `zwlr_gamma_control_manager_v1` | 1 | `Gamma`: a gamma table per output |
//!   | `wl_shm` | bound at 1 | `Capture`: the pool frames are written into |
//!   | `wl_output` | 4 | output names (`name` is version 4), which join `xdg-output` to the heads |
//!   | `wl_seat` | 9 | the seat `activate` and the idle notifications name |
//!
//! - **A connection of its own,** from `$WAYLAND_DISPLAY` (a path given in the config, so a test
//!   can't reach the live compositor). wayland-client's `system` backend; the event queue is read
//!   on the services runtime through an `AsyncFd` on a duplicate of the connection's descriptor,
//!   polled as a source of the actor, with `prepare_read` and `read` inside `try_io` and
//!   `dispatch_pending` after it. Only the first round trip, which reads the globals, runs on the
//!   blocking pool, since libwayland waits for the compositor there. Nothing else waits for the
//!   compositor: requests are queued and flushed, and a full socket buffer is left to the next
//!   flush.
//! - **Toplevels.** `ext-foreign-toplevel-list-v1` gives each window an identifier that never
//!   changes but no state; `zwlr-foreign-toplevel-management-v1` gives state and the actions but
//!   no identifier. A window both announce is matched by application id and title, in
//!   announcement order (sway announces both in creation order, so windows with the same title
//!   pair as they should), once both sides have sent `done`; a match stays. A window only the
//!   list has is listed with `controllable` false; one only the manager has isn't listed while
//!   the list exists. Where the list is missing, the manager's windows get made-up identifiers
//!   (`wlr-N`) that are never reused, and that change when the windows are bound again. The order
//!   is most recently activated first: a window moves to the front when it gets `activated`, and
//!   windows never activated keep the order they were announced in. `output` is the first output
//!   the manager says the window entered. Actions go to the manager's handle: `activate` names
//!   the first seat; unknown ids are logged at debug and dropped. sway 1.12 ignores
//!   `set_minimized`, so `minimized` is only ever true on compositors that have the concept.
//! - **Workspaces.** A batch of events is complete at the manager's `done`; the published list is
//!   built then, never from half a batch. A group's first output names the output of the
//!   workspaces that entered it; a workspace in no group has none. The protocol's `id` is
//!   optional: a workspace without one gets a made-up id (`ws-N`) that holds while the workspaces
//!   are bound, and the protocol's once it arrives. The list keeps the order the compositor
//!   announced (sway: creation order, so not sorted). `activate` sends the request and one
//!   `commit` for every request since the last (actions that arrive together share it). sway
//!   drops an empty workspace once it isn't shown, so a list changes without a request from us.
//! - **Idle.** One `ext_idle_notification_v1` per timeout asked about, made with
//!   `get_idle_notification`: it respects idle inhibitors (a video playing), which is what locking
//!   a screen wants. A timeout of 0 is ignored. The compositor counts from the seat's last input.
//! - **Outputs.** `zwlr_output_manager_v1` announces heads (every output, on or off) with their
//!   modes, and a batch is complete at `done`, whose serial a configuration is made with; the
//!   published list is built then. Logical size comes from `zxdg_output_v1`, matched to the head by
//!   output name; without it, the current mode over the scale after the rotation. Scale isn't in
//!   `xdg-output`: it is the head's. Actions only stage (one property, absolute, last wins).
//!   `apply` plans a complete configuration (the protocol makes it a protocol error to omit a head:
//!   every head present is enabled with all its known properties, or disabled), refuses what can't
//!   be one with a reason (unknown output or mode, a scale of 0 or less, no output left on, nothing
//!   staged), tests it, and applies it only if the test succeeded. `succeeded`, `failed` and
//!   `cancelled` (the serial was outdated) end the attempt of the `test` or `apply` that earned
//!   them, each matched to the configuration that did; the staged changes are dropped once applied
//!   and kept when refused. Properties the compositor rounds (a scale it can't do) show as it did.
//!   A head without modes (a virtual one: sway's headless outputs have a single custom mode,
//!   refresh 0) is listed with that mode.
//! - **Recovery:** a socket that doesn't connect makes the service unavailable until the socket
//!   is there; a broken connection or a protocol error the compositor killed it for restarts the
//!   run.

mod client;
mod clipboard;
mod command;
mod data_control;
mod error;
mod frames;
mod gamma;
mod outputs;
mod service;
mod state;
#[cfg(test)]
mod testing;
mod toplevels;
pub mod view;
mod workspaces;

pub(crate) use command::Command;
pub use error::Error;
pub use gamma::{NEUTRAL_TEMPERATURE, Tint};
pub use outputs::OutputChange;
pub use service::{InputMethodPolicy, Protocols, ProtocolsConfig, compositor_socket};
pub use state::{
    CaptureFailureReason, CaptureState, CaptureTarget, ClipboardEntry, ClipboardKind,
    ClipboardState, EntryId, GammaOutput, GammaState, Head, IdleState, IdleTimeout,
    InputMethodState, InputMethodStatus, InputPurpose, Mode, ModeId, OutputFailureReason, OutputId,
    OutputStatus, OutputsState, ProtocolsState, Region, Selection, Shot, StillStatus, Text,
    Toplevel, ToplevelId, ToplevelsState, Transform, Workspace, WorkspaceId, WorkspacesState,
};
pub use view::capture::{CaptureImages, CaptureView};
pub use view::clipboard::{ClipboardHistory, ClipboardView};
pub use view::gamma::{GammaLease, GammaView};
pub use view::idle::{IdleFor, IdleView};
pub use view::input_method::{InputMethodKeyboard, InputMethodView};
pub use view::outputs::{OutputHead, OutputMode, OutputsView};
pub use view::toplevels::ToplevelsView;
pub use view::workspaces::WorkspacesView;
