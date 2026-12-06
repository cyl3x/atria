//! What the `Sway` global shows: the view types its `.slint` file is generated from, the state the
//! service publishes for both of its globals, and the projection from sway's replies.

use atria_compositor::{CompositorState, CompositorView};
use atria_core::definition::{Action, Length, Project, Shape, View};

use crate::state::{Scratchpad, Snapshot, Window};

/// sway's name for the mode outside any other.
const DEFAULT_MODE: &str = "default";

/// A window of the scratchpad.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "SwayWindow")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, as sway reports them"
)]
pub struct SwayWindow {
    /// sway's container id, which a `[con_id=…]` criterion takes. Stable while the window exists.
    pub id: i64,
    /// The app id, or the X11 class; empty when it has neither.
    pub app_id: String,
    /// Its title; empty when it has none.
    pub title: String,
    /// The id of its workspace; empty while it is hidden in the scratchpad.
    pub workspace_id: String,
    /// The id of its workspace's output; empty while it is hidden in the scratchpad.
    pub output: String,
    /// Whether it has the seat's focus.
    pub focused: bool,
    /// Whether it asks for attention.
    pub urgent: bool,
    /// Whether it floats.
    pub floating: bool,
    /// Whether it is fullscreen itself.
    pub fullscreen: bool,
    /// Its tab group: the id of the outermost tabbed or stacked container around it, or its own
    /// id. The windows of one tab group share it.
    pub group: i64,
    /// The left edge of its box in logical pixels, relative to its workspace's origin; 0 while it
    /// is hidden in the scratchpad.
    pub x: Length,
    /// The top edge of its box, as `x`.
    pub y: Length,
    /// The width of its box in logical pixels.
    pub width: Length,
    /// The height of its box in logical pixels.
    pub height: Length,
    /// Whether it is drawn on its workspace: not behind the front tab of a tabbed or stacked
    /// container, not hidden by a fullscreen window, and not in the scratchpad.
    pub visible: bool,
    /// Its place in its workspace's stacking order, 0 at the bottom: the tiled windows in tree
    /// order, then the floating ones as sway stacks them.
    pub z: i32,
    /// Its relation to the scratchpad.
    pub scratchpad: Scratchpad,
}

/// What only sway has: the scratchpad, the binding mode, raw commands. A config that
/// imports `Sway` is sway-specific; windows and workspaces are `Compositor`'s.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "Sway", availability = "sway")]
pub struct SwayView {
    /// The windows that belong to the scratchpad: the hidden ones first, then those shown on a
    /// workspace. Rows keep their place by `id`.
    #[view(key = id, watched)]
    pub scratchpad: Vec<SwayWindow>,
    /// The binding mode sway is in, such as `resize`; empty in the default mode, which is not a
    /// legal mode name.
    pub mode: String,
}

/// Runs a sway command, such as `mode resize`.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct Run {
    /// The command.
    pub command: String,
}

/// Reads sway's tree and workspaces again. sway sends no event when a layer
/// surface's exclusive zone changes the workspaces' rectangles. The shell reads again by
/// itself when the zone of one of its own windows takes effect, so a config calls this only
/// for the zones of other programs' surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct Refresh;

/// Reads the layout again because the exclusive zone of one of the shell's own windows took
/// effect; the runtime sends it, not a config (`Refresh` is the config's).
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct ZonesApplied;

/// What the sway service publishes: the state of both of its globals, made from the same reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SwayState {
    /// What the `Sway` global shows.
    pub sway: SwayView,
    /// What the `Compositor` global shows.
    pub compositor: CompositorState,
}

impl Project<SwayState> for SwayView {
    fn project(state: &SwayState, (): &()) -> Self {
        state.sway.clone()
    }
}

impl Project<SwayState> for CompositorView {
    fn project(state: &SwayState, (): &()) -> Self {
        CompositorView {
            name: "sway".into(),
            ..atria_compositor::view(&state.compositor)
        }
    }

    fn focused_output(state: &SwayState) -> Option<String> {
        atria_compositor::focused_output(&state.compositor)
    }
}

impl AsRef<CompositorState> for SwayState {
    fn as_ref(&self) -> &CompositorState {
        &self.compositor
    }
}

/// What the global shows of sway's replies: the scratchpad's windows of `snapshot` and the
/// binding mode, which is empty in sway's default one.
pub(crate) fn view(snapshot: &Snapshot, mode: &str) -> SwayView {
    SwayView {
        scratchpad: snapshot.scratchpad.iter().map(window_row).collect(),
        mode: if mode == DEFAULT_MODE {
            String::new()
        } else {
            mode.to_owned()
        },
    }
}

fn window_row(window: &Window) -> SwayWindow {
    SwayWindow {
        id: window.id.0,
        app_id: window.app_id.clone(),
        title: window.title.clone(),
        workspace_id: window.workspace.clone(),
        output: window.output.clone(),
        focused: window.focused,
        urgent: window.urgent,
        floating: window.floating,
        fullscreen: window.fullscreen,
        group: window.group.0,
        x: window.x.into(),
        y: window.y.into(),
        width: window.width.into(),
        height: window.height.into(),
        visible: window.visible,
        z: window.z,
        scratchpad: window.scratchpad,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{GroupId, WindowId};

    fn window(id: i64, workspace: &str) -> Window {
        Window {
            id: WindowId(id),
            app_id: "app".into(),
            title: format!("window {id}"),
            workspace: workspace.into(),
            output: "HEADLESS-1".into(),
            focused: false,
            urgent: false,
            floating: false,
            fullscreen: false,
            identifier: None,
            group: GroupId(id),
            x: 10,
            y: 20,
            width: 300,
            height: 200,
            visible: true,
            z: 0,
            own: false,
            scratchpad: Scratchpad::None,
        }
    }

    fn state() -> SwayView {
        let snapshot = Snapshot {
            scratchpad: vec![Window {
                scratchpad: Scratchpad::Hidden,
                workspace: String::new(),
                ..window(3, "")
            }],
            ..Snapshot::default()
        };
        view(&snapshot, "resize")
    }

    #[test]
    fn the_compositor_is_named_sway() {
        let name = <CompositorView as Project<SwayState>>::project(&SwayState::default(), &()).name;
        assert_eq!(name, "sway");
    }

    #[test]
    fn the_default_mode_is_empty() {
        let snapshot = Snapshot::default();
        assert_eq!(view(&snapshot, "default").mode, "");
        assert_eq!(view(&snapshot, "resize").mode, "resize");
    }

    #[test]
    fn scratchpad_windows_are_rows_with_their_container_ids() {
        let view = state();
        assert_eq!(view.scratchpad.len(), 1);
        assert_eq!(view.scratchpad[0].id, 3);
        assert_eq!(view.scratchpad[0].scratchpad, Scratchpad::Hidden);
        assert_eq!(view.scratchpad[0].workspace_id, "");
    }
}
