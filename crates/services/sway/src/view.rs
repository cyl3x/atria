//! What the `Sway` global shows: the view types its `.slint` file is generated from, the state the
//! service publishes for both of its globals, and the projection from sway's replies.

use atria_compositor::{CompositorState, CompositorView};
use atria_core::definition::{Action, Project, Shape, View};

use crate::reply::{ModeReply, OutputReply};
use crate::state::{Scratchpad, Snapshot, Window};

/// sway's name for the mode outside any other.
const DEFAULT_MODE: &str = "default";

/// An output's mode.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct SwayMode {
    /// Its width in physical pixels, before the rotation.
    pub width: i32,
    /// Its height in physical pixels, before the rotation.
    pub height: i32,
    /// Its refresh rate in hertz; 0 when the output doesn't say.
    pub refresh: f64,
}

/// An output (a monitor). Non-desktop outputs, such as VR headsets, aren't listed.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "SwayOutput")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, as sway reports them"
)]
pub struct SwayOutput {
    /// The connector's name, such as `eDP-1`.
    pub id: String,
    /// The manufacturer as the monitor reports it; `Unknown` when it doesn't.
    pub make: String,
    /// The model as the monitor reports it; `Unknown` when it doesn't.
    pub model: String,
    /// The serial number as the monitor reports it; `Unknown` when it doesn't.
    pub serial: String,
    /// Whether it is enabled.
    pub active: bool,
    /// Whether it's powered on; sway can power an enabled output off.
    pub powered: bool,
    /// Whether it has the seat's focus.
    pub focused: bool,
    /// The left edge of its logical rectangle in the layout.
    pub x: i32,
    /// The top edge of its logical rectangle in the layout.
    pub y: i32,
    /// The width of its logical rectangle.
    pub width: i32,
    /// The height of its logical rectangle.
    pub height: i32,
    /// Its scale; 1 for a disabled output.
    pub scale: f64,
    /// Its current mode; all zero for a disabled output.
    pub mode: SwayMode,
    /// Its rotation in degrees as sway's `transform` names it: 0, 90, 180, or 270.
    pub rotation: i32,
    /// Whether sway's `transform` flips it.
    pub flipped: bool,
    /// The id of the workspace shown on it.
    #[shape(
        has_doc = "Whether it shows a workspace; `current-workspace-id` is meaningful while it does."
    )]
    pub current_workspace_id: Option<String>,
}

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
    pub x: i32,
    /// The top edge of its box, as `x`.
    pub y: i32,
    /// The width of its box in logical pixels.
    pub width: i32,
    /// The height of its box in logical pixels.
    pub height: i32,
    /// Whether it is drawn on its workspace: not behind the front tab of a tabbed or stacked
    /// container, not hidden by a fullscreen window, and not in the scratchpad.
    pub visible: bool,
    /// Its place in its workspace's stacking order, 0 at the bottom: the tiled windows in tree
    /// order, then the floating ones as sway stacks them.
    pub z: i32,
    /// Its relation to the scratchpad.
    pub scratchpad: Scratchpad,
}

/// What only sway has: the outputs, the scratchpad, the binding mode, raw commands. A config that
/// imports `Sway` is sway-specific; windows and workspaces are `Compositor`'s.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "Sway", availability = "sway")]
pub struct SwayView {
    /// The outputs in sway's order, disabled ones included. Rows keep their place by `id`.
    #[view(key = id)]
    pub outputs: Vec<SwayOutput>,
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

/// Reads sway's tree, workspaces and outputs again. sway sends no event when a layer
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
        atria_compositor::view(&state.compositor)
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

/// What the global shows of sway's replies: the desktop outputs in sway's order, the scratchpad's
/// windows of `snapshot` and the binding mode, which is empty in sway's default one.
pub(crate) fn view(snapshot: &Snapshot, outputs: &[OutputReply], mode: &str) -> SwayView {
    SwayView {
        outputs: outputs
            .iter()
            .filter(|output| !output.non_desktop)
            .map(output_row)
            .collect(),
        scratchpad: snapshot.scratchpad.iter().map(window_row).collect(),
        mode: if mode == DEFAULT_MODE {
            String::new()
        } else {
            mode.to_owned()
        },
    }
}

fn output_row(output: &OutputReply) -> SwayOutput {
    SwayOutput {
        id: output.name.clone(),
        make: output.make.clone(),
        model: output.model.clone(),
        serial: output.serial.clone(),
        active: output.active,
        powered: output.power.or(output.dpms).unwrap_or(output.active),
        focused: output.focused,
        x: output.rect.x,
        y: output.rect.y,
        width: output.rect.width,
        height: output.rect.height,
        scale: output.scale.unwrap_or(1.0),
        mode: mode_row(output.current_mode.filter(|_| output.active)),
        rotation: rotation(output.transform.as_deref()),
        flipped: output
            .transform
            .as_deref()
            .is_some_and(|transform| transform.starts_with("flipped")),
        current_workspace_id: output.current_workspace.clone(),
    }
}

/// All zero for an output without a mode.
fn mode_row(mode: Option<ModeReply>) -> SwayMode {
    let mode = mode.unwrap_or_default();
    SwayMode {
        width: mode.width,
        height: mode.height,
        refresh: f64::from(mode.refresh) / 1000.0,
    }
}

/// The degrees in sway's `transform`, such as `flipped-90`; 0 for anything else.
fn rotation(transform: Option<&str>) -> i32 {
    match transform.and_then(|transform| transform.rsplit('-').next()) {
        Some("90") => 90,
        Some("180") => 180,
        Some("270") => 270,
        _ => 0,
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
        x: window.x,
        y: window.y,
        width: window.width,
        height: window.height,
        visible: window.visible,
        z: window.z,
        scratchpad: window.scratchpad,
    }
}

#[cfg(test)]
mod tests {
    use atria_core::definition::Value;

    use super::*;
    use crate::reply;
    use crate::state::{GroupId, WindowId};

    const OUTPUTS: &[u8] = include_bytes!("../tests/fixtures/outputs.json");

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

    fn outputs(json: &str) -> Vec<OutputReply> {
        reply::parse("get_outputs", json.as_bytes()).unwrap()
    }

    fn shown_outputs(json: &str) -> Vec<SwayOutput> {
        view(&Snapshot::default(), &outputs(json), "default").outputs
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
        let outputs = outputs(
            r#"[{"name": "HEADLESS-1", "active": true, "focused": true,
                 "rect": {"x": 5, "y": 6, "width": 1920, "height": 1080},
                 "current_mode": {"width": 1920, "height": 1080, "refresh": 59940},
                 "transform": "90", "current_workspace": "1"},
                {"name": "HEADLESS-2", "active": false}]"#,
        );
        view(&snapshot, &outputs, "resize")
    }

    #[test]
    fn outputs_are_read_as_sway_reports_them() {
        let outputs = shown_outputs(std::str::from_utf8(OUTPUTS).unwrap());
        let first = SwayOutput {
            id: "HEADLESS-1".into(),
            make: "Unknown".into(),
            model: "Unknown".into(),
            serial: "Unknown".into(),
            active: true,
            powered: true,
            focused: true,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.0,
            mode: SwayMode {
                width: 1920,
                height: 1080,
                refresh: 0.0,
            },
            rotation: 0,
            flipped: false,
            current_workspace_id: Some("1".into()),
        };
        let second = SwayOutput {
            id: "HEADLESS-2".into(),
            focused: false,
            x: 1920,
            current_workspace_id: Some("5".into()),
            ..first.clone()
        };
        assert_eq!(outputs, [first, second]);
    }

    #[test]
    fn a_disabled_output_has_scale_one_and_nothing_else() {
        let outputs =
            shown_outputs(r#"[{"name": "DP-1", "active": false, "current_workspace": null}]"#);
        assert_eq!(outputs[0].scale, 1.0);
        assert!(!outputs[0].active);
        assert!(!outputs[0].powered);
        assert_eq!(outputs[0].mode, mode_row(None));
        assert_eq!(outputs[0].current_workspace_id, None);
    }

    #[test]
    fn transforms_split_into_rotation_and_flip() {
        let outputs = shown_outputs(
            r#"[{"name": "A", "transform": "normal"}, {"name": "B", "transform": "270"},
                {"name": "C", "transform": "flipped"}, {"name": "D", "transform": "flipped-90"},
                {"name": "VR", "non_desktop": true}]"#,
        );
        let transforms: Vec<(&str, i32, bool)> = outputs
            .iter()
            .map(|output| (output.id.as_str(), output.rotation, output.flipped))
            .collect();
        assert_eq!(
            transforms,
            [
                ("A", 0, false),
                ("B", 270, false),
                ("C", 0, true),
                ("D", 90, true)
            ]
        );
    }

    #[test]
    fn an_output_before_sway_1_9_has_its_power_from_dpms() {
        let outputs = shown_outputs(
            r#"[{"name": "DP-1", "active": true, "dpms": false,
                 "current_mode": {"width": 2560, "height": 1440, "refresh": 143998}}]"#,
        );
        assert!(!outputs[0].powered);
        assert_eq!(
            outputs[0].mode,
            SwayMode {
                width: 2560,
                height: 1440,
                refresh: 143.998
            }
        );
    }

    #[test]
    fn the_default_mode_is_empty() {
        let snapshot = Snapshot::default();
        assert_eq!(view(&snapshot, &[], "default").mode, "");
        assert_eq!(view(&snapshot, &[], "resize").mode, "resize");
    }

    #[test]
    fn the_refresh_rate_is_in_hertz_and_the_rectangle_is_flat() {
        let view = state();
        let output = &view.outputs[0];
        assert!((output.mode.refresh - 59.94).abs() < 1e-9);
        assert_eq!(
            (output.x, output.y, output.width, output.height),
            (5, 6, 1920, 1080)
        );
    }

    #[test]
    fn an_output_without_a_mode_has_an_all_zero_one() {
        let view = state();
        assert_eq!(
            view.outputs[1].mode,
            SwayMode {
                width: 0,
                height: 0,
                refresh: 0.0
            }
        );
        let row = view.outputs[1].to_value();
        assert_eq!(
            row.field("has-current-workspace-id"),
            Some(&Value::Bool(false))
        );
        assert_eq!(row.field("current-workspace-id"), Some(&Value::from("")));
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
