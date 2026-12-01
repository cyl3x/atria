//! The `Workspaces` global: the compositor's workspaces, which can be activated.

use atria_core::UnavailableReason;
use atria_core::definition::{Action, Project, View};

use crate::ProtocolsState;
use crate::state::{Workspace, WorkspaceId};

/// The workspaces the compositor lists, on any compositor with `ext-workspace-v1`, from the
/// protocols service.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Workspaces",
    availability,
    available_doc = "Whether the service reaches the compositor and the compositor has `ext-workspace-v1`; `availability` is `not-supported` when it hasn't. The list is empty while it isn't."
)]
pub struct WorkspacesView {
    /// Every workspace in the order the compositor announced them, which isn't sorted by name or
    /// number: a bar sorts what it shows. The `id`s stay put.
    #[view(key = id, watched)]
    pub workspaces: Vec<Workspace>,
}

impl Project<ProtocolsState> for WorkspacesView {
    fn project(state: &ProtocolsState, (): &()) -> Self {
        Self {
            workspaces: state.workspaces.workspaces.clone(),
        }
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        super::needs_protocol(state.workspaces.supported)
    }
}

/// Asks the compositor to show the workspace `workspace-id`. The compositor decides; the list
/// changes when it agreed. Does nothing for an `id` that isn't in the list.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Activate {
    /// The workspace's `id`.
    pub workspace_id: WorkspaceId,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::state::WorkspacesState;

    fn workspace(id: &str, output: Option<&str>) -> Workspace {
        Workspace {
            id: WorkspaceId(id.into()),
            name: id.into(),
            number: None,
            output: output.map(Into::into),
            active: id == "1",
            urgent: false,
            hidden: false,
        }
    }

    fn state(supported: bool) -> ProtocolsState {
        ProtocolsState {
            workspaces: Arc::new(WorkspacesState {
                supported: Some(supported),
                workspaces: vec![workspace("2", None), workspace("1", Some("HEADLESS-1"))],
            }),
            ..ProtocolsState::default()
        }
    }

    #[test]
    fn the_workspaces_show_in_the_order_the_compositor_announced_them() {
        let ids: Vec<_> = WorkspacesView::project(&state(true), &())
            .workspaces
            .iter()
            .map(|workspace| workspace.id.0.clone())
            .collect();
        assert_eq!(ids, ["2", "1"]);
    }

    #[test]
    fn a_compositor_without_the_protocol_narrows_the_availability() {
        assert_eq!(
            WorkspacesView::unavailable(&state(false)),
            Some(UnavailableReason::NotSupported)
        );
        assert_eq!(WorkspacesView::unavailable(&state(true)), None);
    }
}
