//! The state a backend publishes and the commands it executes. Plain data: no type of a
//! compositor's IPC appears here.

use atria_core::definition::Shape;

/// What a compositor's backend publishes, as one snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompositorState {
    /// The windows, most recently focused first. Windows the compositor hides away (sway's
    /// scratchpad) are left out; one it shows is in.
    pub windows: Vec<Window>,
    /// The workspaces in the compositor's order.
    pub workspaces: Vec<Workspace>,
    /// The keyboard layouts in the order of the keyboard's configuration; empty while the
    /// compositor reports none.
    pub keyboard_layouts: Vec<KeyboardLayout>,
    /// The index of the active layout in `keyboard_layouts`; `None` when the compositor doesn't
    /// say which.
    pub keyboard_layout: Option<usize>,
}

/// A keyboard layout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
#[shape(name = "CompositorKeyboardLayout")]
pub struct KeyboardLayout {
    /// What `Compositor.set-keyboard-layout` takes: the xkb layout in xkb's notation (`de`,
    /// `us(intl)`), the same on every compositor. Where xkb's registry doesn't know the layout
    /// (none installed, a custom layout), its name, so that it stays unique and not empty.
    pub id: String,
    /// The human description: `German`, `English (US, intl., with dead keys)`; the `id` where
    /// there is none.
    pub name: String,
}

/// A window's identifier: its `ext-foreign-toplevel-list` identifier where the compositor gives
/// one, so it equals `CaptureWindow.id`; otherwise the backend's own id, prefixed so that it can't
/// collide with one (sway: `sway:<container id>`, niri: `niri:<id>`), and is in no `Capture.windows`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WindowId(pub String);

/// A workspace's identifier: what [`Command::ActivateWorkspace`] takes and [`Window::workspace`]
/// holds. Sway: its name. Hyprland: its number as text, or `name:NAME` for a workspace that has
/// only a name. niri: its id as text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkspaceId(pub String);

/// A window on a workspace.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, as the compositors report them and the library's struct mirrors them"
)]
pub struct Window {
    /// Its identifier.
    pub id: WindowId,
    /// The Wayland app id, or the X11 class when there's no app id; empty when there's neither.
    pub app_id: String,
    /// Its title, empty when it has none.
    pub title: String,
    /// The workspace it is on.
    pub workspace: WorkspaceId,
    /// The name of its workspace's output.
    pub output: String,
    /// Whether it has the seat's focus.
    pub focused: bool,
    /// Whether it asks for attention.
    pub urgent: bool,
    /// Whether it floats.
    pub floating: bool,
    /// Whether it's fullscreen itself.
    pub fullscreen: bool,
    /// Whether it's minimized: only where the compositor has the concept.
    pub minimized: bool,
    /// The windows of one tab group share it: the id of its container (sway: the outermost tabbed
    /// or stacked one around the window; Hyprland: the group's first window), or the window's own
    /// id.
    pub group: String,
    /// Its left edge in logical pixels, relative to its workspace's origin.
    pub x: i32,
    /// Its top edge, as `x`.
    pub y: i32,
    /// Its width in logical pixels.
    pub width: i32,
    /// Its height in logical pixels.
    pub height: i32,
    /// Whether it is drawn on its workspace: not behind a front tab, not hidden by a fullscreen
    /// window.
    pub visible: bool,
    /// Its place in its workspace's stacking order, 0 at the bottom.
    pub z: i32,
    /// Whether its process is the shell's, see [`is_shell_process`]: a client can't claim it.
    pub own: bool,
}

/// Whether `pid`, as a compositor reports a window's, is this process: the services run in the
/// shell's process, so a window it owns is one of the shell's `NormalWindow`s. A window without a
/// pid is not.
#[must_use]
pub fn is_shell_process(pid: Option<i64>) -> bool {
    pid == Some(i64::from(std::process::id()))
}

/// A workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct Workspace {
    /// Its identifier.
    pub id: WorkspaceId,
    /// Its name, such as `1` or `2: web`.
    pub name: String,
    /// The number its name starts with, `None` when it doesn't start with one.
    pub number: Option<i32>,
    /// The name of its output.
    pub output: String,
    /// Whether it has the seat's focus.
    pub focused: bool,
    /// Whether its output shows it.
    pub visible: bool,
    /// Whether one of its windows is urgent.
    pub urgent: bool,
    /// The window that gets the focus when the workspace is shown; `None` when it has no window.
    pub front: Option<WindowId>,
    /// The left edge of its area in logical pixels, relative to its output's top left. A window's
    /// `x` adds to it.
    pub x: i32,
    /// The top edge of its area, as `x`.
    pub y: i32,
    /// Its area in logical pixels, without the space bars take.
    pub width: i32,
    /// The height of its area in logical pixels.
    pub height: i32,
    /// Its windows in tree order, the tiled ones first; each is in [`CompositorState::windows`].
    pub windows: Vec<WindowId>,
}

/// What a compositor's backend executes. Absolute: it names its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Focuses the window, switching to its workspace.
    Focus(WindowId),
    /// Asks the window to close, as its close button does: the application may keep it open to
    /// ask about unsaved work.
    Close(WindowId),
    /// Shows the workspace on its output and focuses it.
    ActivateWorkspace(WorkspaceId),
    /// Moves the window to the workspace without following it: the focus stays where it is.
    MoveToWorkspace(WindowId, WorkspaceId),
    /// Makes the window float, or tile again.
    SetFloating(WindowId, bool),
    /// Makes the window fullscreen, or ends its fullscreen.
    SetFullscreen(WindowId, bool),
    /// Minimizes the window, or restores it. A backend whose compositor has no minimize drops it,
    /// and it names no window to look up.
    SetMinimized(WindowId, bool),
    /// Switches the keyboards to the layout with this [`KeyboardLayout::id`]; an id that isn't in
    /// [`CompositorState::keyboard_layouts`] is dropped.
    SetKeyboardLayout(String),
}

impl Command {
    /// Whether it acts on a window, which a backend that doesn't follow the windows has to look
    /// up first.
    #[must_use]
    pub fn names_a_window(&self) -> bool {
        matches!(
            self,
            Self::Focus(_)
                | Self::Close(_)
                | Self::MoveToWorkspace(..)
                | Self::SetFloating(..)
                | Self::SetFullscreen(..)
        )
    }
}
