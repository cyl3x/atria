//! What the `Hyprland` global shows: the view types its `.slint` file is generated from, the state
//! the service publishes for both of its globals, and the actions a config calls.

use atria_compositor::{CompositorState, CompositorView};
use atria_core::definition::{Action, Project, Shape, View};

/// The language the running Hyprland takes its dispatchers in: Lua from 0.57 (and 0.55, 0.56
/// with a Lua config), hyprlang before.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub enum HyprlandLanguage {
    /// Lua: `hl.dsp.exec_cmd("foot")`.
    #[default]
    Lua,
    /// hyprlang: `exec foot`.
    Hyprlang,
}

/// A window of a special workspace.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct HyprlandWindow {
    /// The same id as in `Compositor.windows` and `Capture.windows`.
    pub id: String,
    /// The app id, or the X11 class; empty when it has neither.
    pub app_id: String,
    /// Its title; empty when it has none.
    pub title: String,
    /// Whether it floats.
    pub floating: bool,
    /// Whether it asks for attention.
    pub urgent: bool,
}

/// A special workspace: windows Hyprland shows over a monitor's workspace on request, such as a
/// scratchpad.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct HyprlandSpecialWorkspace {
    /// Its name without `special:`, such as `scratch`.
    pub id: String,
    /// The output it is shown on; empty while it is hidden.
    pub output: String,
    /// Whether an output shows it.
    pub shown: bool,
    /// Its windows, the most recently focused first.
    pub windows: Vec<HyprlandWindow>,
}

/// What only Hyprland has: dispatchers, the submap, special workspaces. A config that imports
/// `Hyprland` is Hyprland-specific; windows and workspaces are `Compositor`'s.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "Hyprland", availability = "Hyprland")]
pub struct HyprlandView {
    /// The language `dispatch` takes.
    pub language: HyprlandLanguage,
    /// The submap the keyboard is in, such as `resize`; empty in the default one.
    pub submap: String,
    /// The special workspaces that have windows or are shown, by `id`.
    #[view(key = id, watched)]
    pub special_workspaces: Vec<HyprlandSpecialWorkspace>,
}

/// Runs a dispatcher as written, as `hyprctl dispatch` does, in `language`:
/// `hl.dsp.exec_cmd("foot")` (Lua) or `exec foot` (hyprlang).
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct Dispatch {
    /// The dispatcher and its argument.
    pub command: String,
}

/// Sends a request as `hyprctl` does, in `language`: `eval hl.config({ general = { gaps_out = 0 } })`
/// (Lua) or `keyword general:gaps_out 0` (hyprlang); `reload`, or a `[[BATCH]]` of them.
/// `dispatch(x)` is `run("dispatch " + x)`.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct Run {
    /// The request, as written after `hyprctl`.
    pub request: String,
}

/// Shows the special workspace `special-workspace-id` on the focused monitor, or hides it where
/// it is shown; Hyprland makes it when it doesn't exist. Nothing happens when it is as wanted.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(setter, target = special_workspace_id)]
pub struct SetSpecialShown {
    /// The special workspace's `id`, its name without `special:`.
    pub special_workspace_id: String,
    /// Whether it is shown.
    pub shown: bool,
}

/// Moves the window with this id to the special workspace `special-workspace-id`, without
/// following it.
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct MoveToSpecial {
    /// The window's id, as in `Compositor.windows`.
    pub window_id: String,
    /// The special workspace's `id`, its name without `special:`.
    pub special_workspace_id: String,
}

/// Reads Hyprland's windows, workspaces and monitors again, for a change Hyprland sends no event
/// for (a window a dispatcher or the mouse resized).
#[derive(Debug, Clone, PartialEq, Eq, Action)]
#[action(command)]
pub struct Refresh;

/// What the Hyprland service publishes: the state of both of its globals, made from the same
/// reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HyprlandState {
    /// What the `Hyprland` global shows.
    pub hyprland: HyprlandView,
    /// What the `Compositor` global shows.
    pub compositor: CompositorState,
}

impl Project<HyprlandState> for HyprlandView {
    fn project(state: &HyprlandState, (): &()) -> Self {
        state.hyprland.clone()
    }
}

impl Project<HyprlandState> for CompositorView {
    fn project(state: &HyprlandState, (): &()) -> Self {
        CompositorView {
            name: "hyprland".into(),
            ..atria_compositor::view(&state.compositor)
        }
    }

    fn focused_output(state: &HyprlandState) -> Option<String> {
        atria_compositor::focused_output(&state.compositor)
    }
}

impl AsRef<CompositorState> for HyprlandState {
    fn as_ref(&self) -> &CompositorState {
        &self.compositor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compositor_is_named_hyprland() {
        let name =
            <CompositorView as Project<HyprlandState>>::project(&HyprlandState::default(), &())
                .name;
        assert_eq!(name, "hyprland");
    }
}
