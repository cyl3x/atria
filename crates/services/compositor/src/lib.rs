//! The `Compositor` global of the `@atria` library: windows on workspaces with their geometry, the
//! focus order, and focusing a window or switching a workspace, one shape on every compositor.
//!
//! This crate is the shape only: [`CompositorState`] is what a backend publishes,
//! [`CompositorView`] is what the global shows (`ui/compositor.slint` is generated from it), and
//! [`Command`] is what a backend executes. A compositor's own crate (`atria-sway`,
//! `atria-hyprland`, `atria-niri`, and `atria-protocols` for any other compositor) declares the
//! global on its service, projects its state to [`CompositorState`] and handles the actions; this
//! crate depends on none of them.
//!
//! # Notes
//!
//! - **One backend per session:** the runtime registers the service of the session's compositor,
//!   Hyprland's where its instance is live, niri's where its socket is, sway's where its socket
//!   is, and the protocols' otherwise. `Compositor` is always declared; it is `not-supported`
//!   where the compositor has neither window protocol. The other services keep only their own
//!   globals.
//! - **Ids** are strings so each compositor keeps its own: a window's `ext-foreign-toplevel-list`
//!   identifier where the compositor gives it (which is `CaptureWindow.id`, and what `Capture`
//!   takes), a backend's own prefixed id where it doesn't (the protocols' `wlr-N` where only
//!   `wlr-foreign-toplevel-management` lists windows); a workspace's name on sway, its number as text
//!   on Hyprland, its id as text on niri.
//! - **Window actions** (`MoveToWorkspace`, `SetFloating`, `SetFullscreen`) are absolute, like
//!   `Focus` and `Close`: a state to set, not a toggle.
//! - **Keyboard layouts:** the ids and descriptions come from the [`xkb`] registry whatever the
//!   compositor names them. A backend reads them from the compositor's events, never by polling,
//!   and chooses which keyboard speaks for the session when there are several (its crate says
//!   how). `SetKeyboardLayout` switches every keyboard.
//! - **Focus facts:** the output of the focused workspace is the focused output the runtime
//!   delivers events to ([`focused_output`]).

mod state;
mod view;
pub mod xkb;

pub use state::{
    Command, CompositorState, KeyboardLayout, Window, WindowId, Workspace, WorkspaceId,
    is_shell_process,
};
pub use view::{
    Activate, ActivateWorkspace, Close, CompositorView, CompositorWindow, CompositorWorkspace,
    FrontOf, MoveToWorkspace, SetFloating, SetFullscreen, SetKeyboardLayout, SetMinimized,
    WindowsOf, focused_output, view,
};
