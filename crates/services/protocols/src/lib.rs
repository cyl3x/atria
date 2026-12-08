//! The Wayland protocols behind the `Outputs`, `Gamma`, `Clipboard`, `Capture` and
//! `InputMethod` globals, on any compositor that has them, and behind `Compositor` where no IPC
//! compositor (sway, Hyprland, niri) answers.
//!
//! [`Protocols`] is one service with a Wayland connection of its own, never the UI thread's. The
//! connection's event queue is read on the services runtime, with no thread of its own. Wayland
//! types stay private: the states are plain data.
//!
//! # What keeps a protocol bound
//!
//! The connection is made when the service starts and stays for the run; it reads the registry
//! and binds nothing. A protocol is bound, and its events followed, only while a counting window
//! reads, asks or places something its global feeds:
//!
//! | Protocol | Bound while |
//! |---|---|
//! | windows | `Capture.windows` or `Compositor.windows` is read (`Compositor.workspaces` binds them for the focused window's output alone, and a title that changes publishes nothing then), a window is the target of a preview or a still, or a window action waits for the windows to arrive (a target not in them is dropped then; 2 s at most) |
//! | workspaces | `Compositor.workspaces` is read, or `activate-workspace` waits for its target |
//! | outputs | `Outputs.outputs` is read, or a change is staged or out: `set-…`, `test` and `apply` bind them until the changes are applied or discarded |
//! | clipboard | `Clipboard.selection` is read or a `ClipboardHistory` is placed; a selection set by the service is served until another client takes it |
//! | capture | `Capture.preview` or `Capture.preview-every` or `Capture.still` is called, or a still was captured and not yet discarded |
//! | gamma | `Gamma.outputs` is read, a tint is set, or a `GammaLease` is placed |
//! | input method | an `InputMethodKeyboard` is placed, where the user allowed it |
//!
//! A compositor without a protocol isn't an error: that global's `available` is false, its
//! `availability` is `not-supported` and its lists are empty. The `wl_output`s, for their names,
//! are bound only while windows, workspaces, outputs, captures or gamma are bound, and the seat
//! only for windows, the clipboard and the input method.
//!
//! # Interfaces
//!
//! As sway 1.12 (wlroots 0.20) advertises them in the headless session:
//!
//! | Interface | Version | Used for |
//! |---|---|---|
//! | `ext_foreign_toplevel_list_v1` | 1 | `Capture.windows` and `Compositor.windows`: the list and the identifiers |
//! | `zwlr_foreign_toplevel_manager_v1` | 3 | `Compositor.windows`: state, `activate`, `close`, `set-fullscreen`, `set-minimized` |
//! | `ext_workspace_manager_v1` | 1 | `Compositor.workspaces` |
//! | `zwlr_output_manager_v1` | 4 | `Outputs`: heads, modes, the configuration transaction |
//! | `zxdg_output_manager_v1` | 3 | `Outputs`: logical sizes |
//! | `ext_data_control_manager_v1` | 1 | `Clipboard` (`zwlr_data_control_manager_v1`, bound at version 1 to 2, only where the ext one is missing) |
//! | `ext_image_copy_capture_manager_v1` | 1 | `Capture`: frames of a source into shared memory |
//! | `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1` | 1 | `Capture`: the sources, an output or a window of `Capture.windows` |
//! | `zwlr_screencopy_manager_v1` | 3 | `Capture`: the fallback for outputs where the ext manager is missing |
//! | `zwlr_gamma_control_manager_v1` | 1 | `Gamma`: a gamma table per output |
//! | `wl_shm` | bound at 1 | `Capture`: the pool frames are written into |
//! | `wl_output` | 4 | output names (`name` is version 4), which join `xdg-output` to the heads |
//! | `wl_seat` | 9 | the seat `activate` names |
//!
//! # Notes
//!
//! - **The connection** is made to the socket in the config (`$WAYLAND_DISPLAY` for
//!   [`ProtocolsConfig::system`]), so a test can't reach the live compositor; see [`Link`]. Only
//!   the first round trip, which reads the globals, waits for the compositor, on the blocking pool.
//!   Requests are queued and flushed, and a full socket buffer is left to the next flush.
//! - **Windows.** `ext-foreign-toplevel-list-v1` gives a window an identifier but no state,
//!   `zwlr-foreign-toplevel-management-v1` state and the actions but no identifier. A window both
//!   announce is matched by application id and title, in announcement order (sway announces both
//!   in creation order, so windows with the same title pair as they should), once both sides have
//!   sent `done`; a match stays. A window only the list has is listed with `controllable` false;
//!   one only the manager has isn't listed while the list exists. Where the list is missing, the
//!   manager's windows get made-up identifiers (`wlr-N`) that are never reused, and that change
//!   when the windows are bound again. A window moves to the front when it gets `activated`.
//!   `output` is the first output the manager says the window entered. Actions go to the
//!   manager's handle: `activate` names the first seat; unknown ids are logged at debug and
//!   dropped. sway 1.12 ignores `set_minimized`, so `minimized` is only ever true on compositors
//!   that have the concept. `Capture.windows` lists the windows only where the ids are list
//!   identifiers; `Compositor` projects the windows and the workspaces (the area of a workspace is
//!   its output's logical size from `Outputs`), see `compositor.rs`.
//! - **Workspaces.** A batch of events is complete at the manager's `done`; the published list is
//!   built then, never from half a batch. The protocol's `id` is optional: a workspace without one
//!   gets a made-up id (`ws-N`) that holds while the workspaces are bound, and the protocol's once
//!   it arrives. `activate` sends the request and one `commit` for every request since the last
//!   (actions that arrive together share it). sway drops an empty workspace once it isn't shown,
//!   so a list changes without a request from us.
//! - **Outputs.** `zwlr_output_manager_v1` announces heads (every output, on or off) with their
//!   modes, and a batch is complete at `done`, whose serial a configuration is made with; the
//!   published list is built then. Logical size comes from `zxdg_output_v1`, matched to the head
//!   by output name; without it, the current mode over the scale after the rotation. Scale isn't
//!   in `xdg-output`: it is the head's. Actions only stage (one property, absolute, last wins).
//!   `apply` plans a complete configuration (the protocol makes it a protocol error to omit a head:
//!   every head present is enabled with all its known properties, or disabled), refuses what can't
//!   be one with a reason (unknown output or mode, a scale of 0 or less, no output left on,
//!   nothing staged), tests it, and applies it only if the test succeeded. `succeeded`, `failed`
//!   and `cancelled` (the serial was outdated) end the attempt of the `test` or `apply` that
//!   earned them, each matched to the configuration that did; the staged changes are dropped once
//!   applied and kept when refused. Properties the compositor rounds (a scale it can't do) show
//!   as it did. sway's headless outputs have a single custom mode with refresh 0, which the head
//!   lists.
//! - **Recovery:** a socket that doesn't connect makes the service unavailable until the socket
//!   is there; a broken connection, or a protocol error the compositor killed it for, restarts the
//!   run.

mod client;
mod clipboard;
mod command;
mod compositor;
mod data_control;
mod error;
mod frames;
mod gamma;
mod link;
mod outputs;
mod sample;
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
pub use link::Link;
pub use outputs::OutputChange;
pub use service::{InputMethodPolicy, Protocols, ProtocolsConfig, compositor_socket};
pub use state::{
    CaptureFailureReason, CaptureState, CaptureTarget, ClipboardEntry, ClipboardKind,
    ClipboardState, EntryId, GammaOutput, GammaState, Head, InputMethodState, InputMethodStatus,
    InputPurpose, Mode, ModeId, OutputFailureReason, OutputId, OutputStatus, OutputsState,
    ProtocolsState, Region, Selection, Shot, Text, Toplevel, ToplevelId, ToplevelsState, Transform,
    Workspace, WorkspaceId, WorkspacesState,
};
pub use view::capture::{CaptureView, CaptureWindow};
pub use view::clipboard::{ClipboardHistory, ClipboardView};
pub use view::gamma::{GammaLease, GammaView};
pub use view::input_method::{InputMethodKeyboard, InputMethodView};
pub use view::outputs::{Output, OutputMode, OutputsView};
