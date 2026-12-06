//! What the `Niri` global shows: the view type its `.slint` file is generated from, the state the
//! service publishes for both of its globals, and the actions a config calls.

use atria_compositor::{CompositorState, CompositorView};
use atria_core::definition::{Project, View};

/// What only niri has: the overview and raw actions. A config that imports `Niri` is
/// niri-specific; windows and workspaces are `Compositor`'s.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "Niri", availability = "niri")]
pub struct NiriView {
    /// Whether the overview is open.
    pub overview_open: bool,
}

/// Opens the overview, or closes it.
#[derive(Debug, Clone, PartialEq, Eq, atria_core::definition::Action)]
#[action(setter, target = none)]
pub struct SetOverviewOpen {
    /// Whether it is to be open.
    pub open: bool,
}

/// Runs a niri action given as JSON, the form niri's IPC takes: one object whose key is the
/// action, such as `{"FocusWindowPrevious": {}}` or `{"Spawn": {"command": ["foot"]}}`. Text
/// that isn't one JSON object, and an action niri refuses, are logged.
#[derive(Debug, Clone, PartialEq, Eq, atria_core::definition::Action)]
#[action(command)]
pub struct Action {
    /// The action.
    pub json: String,
}

/// What the niri service publishes: the state of both of its globals, made from the same events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NiriState {
    /// What the `Niri` global shows.
    pub niri: NiriView,
    /// What the `Compositor` global shows.
    pub compositor: CompositorState,
}

impl Project<NiriState> for NiriView {
    fn project(state: &NiriState, (): &()) -> Self {
        state.niri.clone()
    }
}

impl Project<NiriState> for CompositorView {
    fn project(state: &NiriState, (): &()) -> Self {
        CompositorView {
            name: "niri".into(),
            ..atria_compositor::view(&state.compositor)
        }
    }

    fn focused_output(state: &NiriState) -> Option<String> {
        atria_compositor::focused_output(&state.compositor)
    }
}

impl AsRef<CompositorState> for NiriState {
    fn as_ref(&self) -> &CompositorState {
        &self.compositor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compositor_is_named_niri() {
        let name = <CompositorView as Project<NiriState>>::project(&NiriState::default(), &()).name;
        assert_eq!(name, "niri");
    }
}
