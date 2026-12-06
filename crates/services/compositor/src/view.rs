//! What the `Compositor` global shows: the view types its `.slint` file is generated from, the
//! projection from the published [`CompositorState`] onto them, and the actions a config calls.

use atria_core::definition::{
    Action, FunctionOver, Length, Project, PropertyId, Query, Shape, View,
};

use crate::{Command, CompositorState, KeyboardLayout, Window, WindowId, Workspace, WorkspaceId};

/// A window.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "CompositorWindow")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, as the compositors report them"
)]
pub struct CompositorWindow {
    /// The window's `ext-foreign-toplevel-list` identifier, so it equals `CaptureWindow.id` and is
    /// what `Capture` takes. A window the compositor gives none has the compositor's own id,
    /// prefixed (`sway:` on sway) so that it never equals a `CaptureWindow.id`. Stable while the
    /// window exists, except where only `wlr-foreign-toplevel-management` lists windows: the
    /// protocols make an id up there (`wlr-N`), which changes when the windows are bound again
    /// (a window that reads `Capture.windows` or `Compositor.windows` keeps them bound).
    pub id: String,
    /// The app id, or the X11 class; empty when it has neither.
    pub app_id: String,
    /// Its title; empty when it has none.
    pub title: String,
    /// The id of its workspace.
    pub workspace_id: String,
    /// Its workspace's index in `Compositor.workspaces`.
    #[shape(
        has_doc = "Whether it has a workspace: `workspace-index` is meaningful while it does.",
        note = "an index: Slint can't look a row up by its key"
    )]
    pub workspace_index: Option<u32>,
    /// The name of its workspace's output, as `Screen.name` holds it; from the protocols, the
    /// first output the window entered.
    pub output: String,
    /// Whether it has the seat's focus.
    pub focused: bool,
    /// Whether it asks for attention.
    pub urgent: bool,
    /// Whether it floats.
    pub floating: bool,
    /// Whether it is fullscreen itself; always false on niri, which doesn't say.
    pub fullscreen: bool,
    /// Whether it is minimized; always false where the compositor has no minimize (sway,
    /// Hyprland and niri).
    pub minimized: bool,
    /// Its tab group: the windows of one tabbed or stacked container share it, so the box of the
    /// front tab can stand for them. A window outside one has a group of its own.
    pub group: String,
    /// The left edge of its box in logical pixels, relative to its workspace's origin. Floating
    /// and fullscreen windows can reach beyond the workspace's rectangle.
    pub x: Length,
    /// The top edge of its box, as `x`.
    pub y: Length,
    /// The width of its box in logical pixels.
    pub width: Length,
    /// The height of its box in logical pixels.
    pub height: Length,
    /// Whether it is drawn on its workspace: not behind the front tab of a tabbed or stacked
    /// container, not hidden by a fullscreen window.
    pub visible: bool,
    /// Its place in its workspace's stacking order, 0 at the bottom: the tiled windows in tree
    /// order, then the floating ones as the compositor stacks them. A Slint `z:` takes it.
    pub z: i32,
    /// Whether it is one of the shell's own windows, a `NormalWindow` of the config: the window's
    /// process is the shell's, which a client can't claim. A switcher or a dock leaves such
    /// windows out with `Lists.equals("own", "false")`. Always false from the protocols, which
    /// know no process.
    pub own: bool,
}

/// A workspace.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct CompositorWorkspace {
    /// What `Compositor.activate-workspace` takes and `CompositorWindow.workspace-id` holds: its
    /// name on sway; on Hyprland its number as text, or `name:NAME` for a workspace that has only
    /// a name; on niri its own id as text, which stays when workspaces are reordered; from the
    /// protocols the `ext-workspace` id, or a made-up `ws-N` while it sends none.
    pub id: String,
    /// Its name, such as `1` or `2: web`; the same as `id` on sway.
    pub name: String,
    /// The number its name starts with; from the protocols, the first `ext-workspace` coordinate,
    /// which may count from 0.
    #[shape(
        has_doc = "Whether its name starts with a number (from the protocols: whether it has a coordinate): `number` is meaningful while it does."
    )]
    pub number: Option<i32>,
    /// The name of its output, as `Screen.name` holds it.
    pub output: String,
    /// Whether it has the seat's focus.
    pub focused: bool,
    /// Whether its output shows it.
    pub visible: bool,
    /// Whether one of its windows is urgent.
    pub urgent: bool,
    /// The left edge of its area in logical pixels, relative to its output's top left: a window's
    /// `x` adds to it to give the window's place on the output.
    pub x: Length,
    /// The top edge of its area, as `x`.
    pub y: Length,
    /// The width of its area in logical pixels, without the space bars take: the scale of its
    /// windows' boxes. On niri and from the protocols, the whole output.
    pub width: Length,
    /// The height of its area in logical pixels.
    pub height: Length,
}

/// The windows on workspaces, on whichever compositor the session runs.
///
/// A window's place in its workspace is its `x`, `y`, `width` and `height` in logical pixels
/// relative to the workspace's origin (the workspace's `x` and `y` on its output), `visible` and
/// `z`. niri up to 26.04 gives a tiled window no position: its `x` and `y` are 0 and `visible` is
/// false. A miniature of a workspace is
/// `for window in Compositor.windows-of(ws.id): Rectangle { visible: window.visible; … }` with
/// `x: window.x / ws.width * parent.width` and `z: window.z`.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Compositor",
    availability,
    needed,
    available_doc = "Whether a compositor answers; the rest is empty while none does."
)]
pub struct CompositorView {
    /// The compositor serving the session, in lower case: `sway`, `hyprland` or `niri`. Empty
    /// where the compositor's own protocols serve it, which name no compositor.
    pub name: String,
    /// Most recently focused first: the focused window, then the one before it. Windows the
    /// compositor hides away (sway's scratchpad) are left out; one it shows is in. Rows keep
    /// their place by `id`.
    #[view(key = id, watched)]
    pub windows: Vec<CompositorWindow>,
    /// The workspaces in the compositor's order. Rows keep their place by `id`.
    #[view(key = id, watched)]
    pub workspaces: Vec<CompositorWorkspace>,
    /// The keyboard layouts in the order of the keyboard's configuration; empty while the
    /// compositor reports none. A switcher is worth showing only while it has more than one.
    /// Rows keep their place by `id`.
    #[view(key = id)]
    pub keyboard_layouts: Vec<KeyboardLayout>,
    /// The active layout, a copy of its row of `keyboard-layouts`; meaningful while
    /// `has-keyboard-layout`.
    #[view(has_doc = "Whether the compositor says which layout is active.")]
    pub keyboard_layout: Option<KeyboardLayout>,
}

/// The windows of the workspace with this id in tree order, the tiled ones first; each is also in
/// `Compositor.windows`. Empty for an id that isn't listed.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = Vec<CompositorWindow>)]
pub struct WindowsOf {
    /// The workspace's `id`.
    pub workspace_id: String,
}

/// The id of the window that gets the focus when switching to the workspace with this id,
/// `Compositor.activate(Compositor.front-of(ws.id))`; empty while it has no window.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = String)]
pub struct FrontOf {
    /// The workspace's `id`.
    pub workspace_id: String,
}

/// Over the state of a service that holds a [`CompositorState`] beside its own (`AsRef`).
impl<S: AsRef<CompositorState>> FunctionOver<S> for WindowsOf {
    const READS: &'static [PropertyId] = &[CompositorView::WINDOWS];

    fn answer_over(&self, state: &S, (): &()) -> Vec<CompositorWindow> {
        let state = state.as_ref();
        let Some(workspace) = find(state, &self.workspace_id) else {
            return Vec::new();
        };
        workspace
            .windows
            .iter()
            .filter_map(|id| state.windows.iter().find(|window| window.id == *id))
            .map(|window| window_row(window, workspace_index(state, window)))
            .collect()
    }
}

impl<S: AsRef<CompositorState>> FunctionOver<S> for FrontOf {
    const READS: &'static [PropertyId] = &[CompositorView::WINDOWS];

    fn answer_over(&self, state: &S, (): &()) -> String {
        let state = state.as_ref();
        find(state, &self.workspace_id)
            .and_then(|workspace| workspace.front.as_ref())
            .map(|id| id.0.clone())
            .unwrap_or_default()
    }
}

impl AsRef<CompositorState> for CompositorState {
    fn as_ref(&self) -> &CompositorState {
        self
    }
}

fn find<'a>(state: &'a CompositorState, id: &str) -> Option<&'a Workspace> {
    state
        .workspaces
        .iter()
        .find(|workspace| workspace.id.0 == id)
}

/// Activates the window with this id: switches to its workspace and focuses it.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct Activate {
    /// The window's `id`.
    pub window_id: String,
}

/// Asks the window with this id to close, as its close button does: the application may keep
/// it open to ask about unsaved work. An id that isn't listed is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct Close {
    /// The window's `id`.
    pub window_id: String,
}

/// Shows the workspace with this id on its output and focuses it.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct ActivateWorkspace {
    /// The workspace's `id`.
    pub workspace_id: String,
}

/// Moves the window with this id to the workspace with this id, without following it: the
/// focus stays where it is. An id that isn't listed is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct MoveToWorkspace {
    /// The window's `id`.
    pub window_id: String,
    /// The workspace's `id`.
    pub workspace_id: String,
}

/// Makes the window with this id float (`true`) or tile again (`false`). Absolute: a window
/// that already is so stays. An id that isn't listed is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = window_id)]
pub struct SetFloating {
    /// The window's `id`.
    pub window_id: String,
    /// Whether it floats.
    pub floating: bool,
}

/// Makes the window with this id fullscreen (`true`) or ends its fullscreen (`false`).
/// Absolute: a window that already is so stays. An id that isn't listed is ignored, and so is every
/// id on niri, which can only toggle. On Hyprland with a hyprlang config the window gets the focus
/// first: its dispatcher acts on the focused window only.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = window_id)]
pub struct SetFullscreen {
    /// The window's `id`.
    pub window_id: String,
    /// Whether it is fullscreen.
    pub fullscreen: bool,
}

/// Minimizes the window with this id (`true`) or restores it (`false`). Absolute. Does nothing
/// where the compositor has no minimize (sway, Hyprland and niri), and for an id that isn't
/// listed.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = window_id)]
pub struct SetMinimized {
    /// The window's `id`.
    pub window_id: String,
    /// Whether it is minimized.
    pub minimized: bool,
}

/// Switches every keyboard to the layout with this id. An id that isn't in `keyboard-layouts`
/// is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = none)]
pub struct SetKeyboardLayout {
    /// The layout's `id`.
    pub layout_id: String,
}

impl From<Activate> for Command {
    fn from(action: Activate) -> Self {
        Self::Focus(WindowId(action.window_id))
    }
}

impl From<Close> for Command {
    fn from(action: Close) -> Self {
        Self::Close(WindowId(action.window_id))
    }
}

impl From<ActivateWorkspace> for Command {
    fn from(action: ActivateWorkspace) -> Self {
        Self::ActivateWorkspace(WorkspaceId(action.workspace_id))
    }
}

impl From<MoveToWorkspace> for Command {
    fn from(action: MoveToWorkspace) -> Self {
        Self::MoveToWorkspace(WindowId(action.window_id), WorkspaceId(action.workspace_id))
    }
}

impl From<SetFloating> for Command {
    fn from(action: SetFloating) -> Self {
        Self::SetFloating(WindowId(action.window_id), action.floating)
    }
}

impl From<SetFullscreen> for Command {
    fn from(action: SetFullscreen) -> Self {
        Self::SetFullscreen(WindowId(action.window_id), action.fullscreen)
    }
}

impl From<SetMinimized> for Command {
    fn from(action: SetMinimized) -> Self {
        Self::SetMinimized(WindowId(action.window_id), action.minimized)
    }
}

impl From<SetKeyboardLayout> for Command {
    fn from(action: SetKeyboardLayout) -> Self {
        Self::SetKeyboardLayout(action.layout_id)
    }
}

impl Project<CompositorState> for CompositorView {
    fn project(state: &CompositorState, (): &()) -> Self {
        view(state)
    }

    fn focused_output(state: &CompositorState) -> Option<String> {
        focused_output(state)
    }
}

/// What the global shows of the compositor's state.
#[must_use]
pub fn view(state: &CompositorState) -> CompositorView {
    CompositorView {
        name: String::new(),
        workspaces: state.workspaces.iter().map(workspace_row).collect(),
        windows: state
            .windows
            .iter()
            .map(|window| window_row(window, workspace_index(state, window)))
            .collect(),
        keyboard_layouts: state.keyboard_layouts.clone(),
        keyboard_layout: state
            .keyboard_layout
            .and_then(|index| state.keyboard_layouts.get(index))
            .cloned(),
    }
}

/// The output of the focused workspace.
#[must_use]
pub fn focused_output(state: &CompositorState) -> Option<String> {
    state
        .workspaces
        .iter()
        .find(|workspace| workspace.focused)
        .map(|workspace| workspace.output.clone())
}

/// The index of `window`'s workspace in the state's workspaces, `None` when it has none.
fn workspace_index(state: &CompositorState, window: &Window) -> Option<u32> {
    state
        .workspaces
        .iter()
        .position(|workspace| workspace.id == window.workspace)
        .and_then(|index| u32::try_from(index).ok())
}

fn workspace_row(workspace: &Workspace) -> CompositorWorkspace {
    CompositorWorkspace {
        id: workspace.id.0.clone(),
        name: workspace.name.clone(),
        number: workspace.number,
        output: workspace.output.clone(),
        focused: workspace.focused,
        visible: workspace.visible,
        urgent: workspace.urgent,
        x: workspace.x.into(),
        y: workspace.y.into(),
        width: workspace.width.into(),
        height: workspace.height.into(),
    }
}

fn window_row(window: &Window, workspace_index: Option<u32>) -> CompositorWindow {
    CompositorWindow {
        id: window.id.0.clone(),
        app_id: window.app_id.clone(),
        title: window.title.clone(),
        workspace_id: window.workspace.0.clone(),
        workspace_index,
        output: window.output.clone(),
        focused: window.focused,
        urgent: window.urgent,
        floating: window.floating,
        fullscreen: window.fullscreen,
        minimized: window.minimized,
        group: window.group.clone(),
        x: window.x.into(),
        y: window.y.into(),
        width: window.width.into(),
        height: window.height.into(),
        visible: window.visible,
        z: window.z,
        own: window.own,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::definition::{Definition, GlobalDef, Value, check_generated};

    use super::*;

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let definition = Definition::new("compositor").global(
            GlobalDef::new::<CompositorView, CompositorState>()
                .action::<Activate>()
                .action::<Close>()
                .action::<ActivateWorkspace>()
                .action::<MoveToWorkspace>()
                .action::<SetFloating>()
                .action::<SetFullscreen>()
                .action::<SetMinimized>()
                .action::<SetKeyboardLayout>()
                .function::<WindowsOf, CompositorState, ()>()
                .function::<FrontOf, CompositorState, ()>(),
        );
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&definition, &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    fn window(id: &str, workspace: &str) -> Window {
        Window {
            id: WindowId(id.into()),
            app_id: "app".into(),
            title: format!("window {id}"),
            workspace: WorkspaceId(workspace.into()),
            output: "HEADLESS-1".into(),
            focused: false,
            urgent: false,
            floating: false,
            fullscreen: false,
            minimized: false,
            group: id.into(),
            x: 10,
            y: 20,
            width: 300,
            height: 200,
            visible: true,
            z: 0,
            own: false,
        }
    }

    fn workspace(id: &str, focused: bool, windows: &[&str]) -> Workspace {
        Workspace {
            id: WorkspaceId(id.into()),
            name: id.into(),
            number: id.parse().ok(),
            output: format!("output-{id}"),
            focused,
            visible: focused,
            urgent: false,
            front: windows.first().map(|id| WindowId((*id).into())),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            windows: windows.iter().map(|id| WindowId((*id).into())).collect(),
        }
    }

    fn state() -> CompositorState {
        CompositorState {
            windows: vec![window("a", "2"), window("b", "2"), window("c", "1")],
            workspaces: vec![
                workspace("1", false, &["c"]),
                workspace("2", true, &["b", "a"]),
            ],
            ..CompositorState::default()
        }
    }

    #[test]
    fn a_workspaces_windows_come_from_a_function_in_its_order() {
        let ids = |windows: Vec<CompositorWindow>| {
            windows
                .into_iter()
                .map(|window| window.id)
                .collect::<Vec<_>>()
        };
        let state = state();
        let of = |id: &str| WindowsOf {
            workspace_id: id.into(),
        };
        assert_eq!(ids(of("2").answer_over(&state, &())), ["b", "a"]);
        assert_eq!(of("gone").answer_over(&state, &()), []);
        assert_eq!(
            of("2").answer_over(&state, &())[1],
            view(&state).windows[0],
            "the row is the one of `windows`"
        );
        assert_eq!(
            <WindowsOf as FunctionOver<CompositorState>>::READS,
            [CompositorView::WINDOWS]
        );
        assert_eq!(
            <FrontOf as FunctionOver<CompositorState>>::READS,
            [CompositorView::WINDOWS]
        );
    }

    #[test]
    fn a_window_has_its_workspaces_index_only_while_the_workspace_exists() {
        let mut state = state();
        state.windows.push(window("d", "gone"));
        let view = view(&state);
        assert_eq!(view.windows[0].workspace_index, Some(1));
        assert_eq!(view.windows[2].workspace_index, Some(0));
        assert_eq!(view.windows[3].workspace_index, None);
        let row = view.windows[3].to_value();
        assert_eq!(row.field("has-workspace-index"), Some(&Value::Bool(false)));
        let row = view.windows[0].to_value();
        assert_eq!(row.field("has-workspace-index"), Some(&Value::Bool(true)));
        assert_eq!(row.field("workspace-index"), Some(&Value::Number(1.0)));
    }

    #[test]
    fn the_front_is_empty_while_a_workspace_has_no_window() {
        let mut state = state();
        state.workspaces[0] = workspace("1", false, &[]);
        let front = |id: &str| {
            FrontOf {
                workspace_id: id.into(),
            }
            .answer_over(&state, &())
        };
        assert_eq!(front("2"), "b");
        assert_eq!(front("1"), "");
        assert_eq!(front("gone"), "");
    }

    #[test]
    fn the_focused_output_is_the_focused_workspaces() {
        assert_eq!(focused_output(&state()).as_deref(), Some("output-2"));
        assert_eq!(focused_output(&CompositorState::default()), None);
        assert_eq!(
            <CompositorView as Project<CompositorState>>::focused_output(&state()).as_deref(),
            Some("output-2")
        );
    }

    #[test]
    fn the_actions_are_the_commands() {
        let id = || "x".to_owned();
        assert_eq!(
            Command::from(Activate { window_id: id() }),
            Command::Focus(WindowId(id()))
        );
        assert_eq!(
            Command::from(Close { window_id: id() }),
            Command::Close(WindowId(id()))
        );
        assert_eq!(
            Command::from(ActivateWorkspace {
                workspace_id: "2: web".into()
            }),
            Command::ActivateWorkspace(WorkspaceId("2: web".into()))
        );
        assert_eq!(
            Command::from(MoveToWorkspace {
                window_id: id(),
                workspace_id: "2: web".into()
            }),
            Command::MoveToWorkspace(WindowId(id()), WorkspaceId("2: web".into()))
        );
        assert_eq!(
            Command::from(SetFloating {
                window_id: id(),
                floating: true
            }),
            Command::SetFloating(WindowId(id()), true)
        );
        assert_eq!(
            Command::from(SetFullscreen {
                window_id: id(),
                fullscreen: false
            }),
            Command::SetFullscreen(WindowId(id()), false)
        );
        assert_eq!(
            Command::from(SetMinimized {
                window_id: id(),
                minimized: true
            }),
            Command::SetMinimized(WindowId(id()), true)
        );
        assert_eq!(
            Command::from(SetKeyboardLayout {
                layout_id: "de".into()
            }),
            Command::SetKeyboardLayout("de".into())
        );
    }

    #[test]
    fn the_active_layout_is_a_copy_of_its_row_while_known() {
        let mut state = state();
        assert_eq!(view(&state).keyboard_layout, None);
        let row = |id: &str, name: &str| KeyboardLayout {
            id: id.into(),
            name: name.into(),
        };
        state.keyboard_layouts = vec![row("us", "English (US)"), row("de", "German")];
        state.keyboard_layout = Some(1);
        let shown = view(&state);
        let german = row("de", "German");
        assert_eq!(shown.keyboard_layout, Some(german.clone()));
        assert_eq!(shown.keyboard_layouts[1], german);
        state.keyboard_layout = Some(5);
        assert_eq!(view(&state).keyboard_layout, None);
    }
}
