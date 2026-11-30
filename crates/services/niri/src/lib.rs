//! The niri service: the `Compositor` global's windows on workspaces with their geometry, the
//! focus order, and focusing a window or switching a workspace by an id the shell knows, from
//! niri's IPC socket.
//!
//! [`Niri`] is an actor on atria-core's runtime. It publishes one [`NiriState`], which two globals
//! of the `@atria` library show: `Niri` ([`NiriView`]: the overview; `ui/niri.slint` is generated
//! from it) and `Compositor`, which holds the `atria-compositor` crate's plain data
//! ([`CompositorState`](atria_compositor::CompositorState)); niri's JSON types stay private. The
//! runtime registers it as the service of `Compositor` where the session is niri's, and with the
//! `Niri` global alone otherwise (Hyprland's and sway's services do the same).
//!
//! # Notes
//!
//! - **Versions:** 25.08 and later, the first with window positions and sizes. An older niri is
//!   unavailable with the reason `not supported`. niri adds fields and variants between releases
//!   and asks clients to ignore them: the crate reads the name of each event first and skips one it
//!   doesn't know, and every field has a default. An event it knows with a payload it can't read
//!   restarts the run, which takes niri's whole state again.
//! - **Socket:** `$NIRI_SOCKET`, one JSON value per line. The service keeps two connections on
//!   tokio, no thread of its own: one runs `EventStream`, which sends the whole state first and
//!   every change after it, and one takes the requests (`Version`, `Outputs`, the commands). The
//!   variable is set by niri for its children only, which is why the session is recognised by it. A
//!   socket nobody listens on doesn't count, since a user manager that outlives a niri session
//!   keeps the variable ([`socket_from_environment`]).
//! - **State:** workspaces, windows, their layouts, the keyboard layouts and the overview come from
//!   the events alone, and are projected to [`CompositorState`](atria_compositor::CompositorState),
//!   which wakes nobody while it is equal. The state is kept whatever reads it, but the windows
//!   are published only while a window reads them or calls `windows-of` or `front-of`; the
//!   workspaces then hold no windows. Nothing is polled and no event is followed by a read,
//!   except for the outputs: niri has no event for them, so `Outputs` is read again on
//!   `WorkspacesChanged` and `ConfigLoaded`, and a scale change shows with the next of those.
//! - **Window ids:** `niri:<id>`. The IPC doesn't give the `ext-foreign-toplevel-list` identifier,
//!   so `Compositor.windows` and `Toplevels` don't meet by id on niri. A window without a workspace
//!   (one that is being opened) isn't listed.
//! - **Workspace ids:** niri's workspace id as text, which stays when workspaces are reordered. The
//!   name is niri's name, else `idx`, the position on its output, and the `number` is what the
//!   name starts with (`idx` for an unnamed one). The workspaces are listed by output, then
//!   `idx`; niri sends them in no order.
//! - **Focus order:** the windows by `WindowFocusChanged` in the order it arrived, as sway's. A
//!   window that opens with the focus gets none, so its own flag moves the focus; closing the last
//!   window of a workspace sends `WindowFocusChanged` without a window. The first state is ordered
//!   by the focus timestamps on niri 25.11 and later; 25.08 has none, and its first state keeps
//!   the order niri sends.
//! - **Geometry:** a window's `x` and `y` are its position in the workspace view, relative to its
//!   output, and `width` and `height` its tile's size. niri 26.04 gives a position only for
//!   floating windows. A tiled one has its size, `x` and `y` 0 and `visible: false`, so that
//!   geometry-based UI leaves it out instead of drawing it wrong; a niri that gives the position
//!   (the tile's `tile_pos_in_workspace_view` is read whenever it is there) needs no change here.
//!   The workspace's area is `0`, `0` and its output's logical size: niri doesn't expose the
//!   working area. `visible` is false too for a window on a workspace its output doesn't show.
//!   `z` puts floating windows above tiled ones, each by focus with the latest on top. A
//!   workspace's `windows` lists tiled windows by column and row, then floating ones by focus.
//! - **Fullscreen:** the IPC doesn't tell it, so `fullscreen` is false, and `SetFullscreen` is
//!   dropped with a debug line: niri has only a toggle. `group` is the window's own id.
//! - **Keyboard layouts:** `KeyboardLayoutsChanged` names the layouts as xkb describes them
//!   (`German`), which the xkb registry ([`atria_compositor::xkb::Registry`]) turns into ids;
//!   `KeyboardLayoutSwitched` gives the active index. `SetKeyboardLayout` finds the id's index.
//! - **Commands** are absolute and name niri's ids, looked up in the latest state; a target that
//!   isn't listed does nothing (a debug line). `Activate` is `FocusWindow`, `ActivateWorkspace`
//!   `FocusWorkspace`, `MoveToWorkspace` `MoveWindowToWorkspace` without following the window,
//!   `SetFloating` `MoveWindowToFloating` or `MoveWindowToTiling`. The text of a request is built
//!   from what niri reported. One a niri refuses is a `warn` line naming the request.
//! - **Bindings:** a niri binding can only start a process: `Mod+Tab { spawn "atria" "msg" "call"
//!   "switcher-next"; }`.
//! - **`Niri.action`** sends `{"Action": …}` with the config's JSON, which must be one object (the
//!   config is the user's own, as for `Sway.run`); anything else is refused with a `warn` line.
//!   `set-overview-open` is `OpenOverview` or `CloseOverview`, and the property follows
//!   `OverviewOpenedOrClosed`.
//! - **Recovery:** a missing socket is unavailable, resolved by an inotify watch on its directory,
//!   unless the directory is gone: a socket path names one niri instance, which doesn't come back;
//!   every other failure is a restart after a backoff, a request that isn't answered in 5 seconds
//!   and a stream that doesn't send its state in that time included.

mod command;
mod error;
mod ipc;
mod reply;
mod service;
mod state;
mod view;

pub use error::Error;
pub use ipc::{is_live, socket_from_environment};
pub use service::{Niri, NiriConfig};
pub use view::{Action, NiriState, NiriView, SetOverviewOpen};
