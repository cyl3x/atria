use super::Client;
use std::collections::HashMap;

use tracing::debug;
use wayland_client::backend::ObjectId;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_group_handle_v1::{
    self, ExtWorkspaceGroupHandleV1,
};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_handle_v1::{
    self, ExtWorkspaceHandleV1,
};
use wayland_protocols::ext::workspace::v1::client::ext_workspace_manager_v1::{
    self, ExtWorkspaceManagerV1,
};

use crate::state::{WorkspaceId, WorkspacesState};
use crate::workspaces;

#[derive(Default)]
pub(super) struct LiveWorkspaces {
    manager: Option<ExtWorkspaceManagerV1>,
    handles: HashMap<ObjectId, ExtWorkspaceHandleV1>,
    groups: HashMap<ObjectId, ExtWorkspaceGroupHandleV1>,
    book: workspaces::Book<ObjectId>,
    commit_pending: bool,
    /// Whether the first batch of the manager arrived, or there is no manager to send one.
    pub(super) settled: bool,
}

impl Client {
    pub(super) fn start_workspaces(&mut self) {
        let manager = self.globals.bind(&self.qh, 1..=1, ()).ok();
        debug!(manager = manager.is_some(), "watching workspaces");
        self.workspaces = Some(LiveWorkspaces {
            settled: manager.is_none(),
            manager,
            ..LiveWorkspaces::default()
        });
        self.refresh_workspaces();
    }

    pub(super) fn stop_workspaces(&mut self) {
        let Some(live) = self.workspaces.take() else {
            return;
        };
        for handle in live.handles.into_values() {
            handle.destroy();
        }
        for group in live.groups.into_values() {
            group.destroy();
        }
        if let Some(manager) = live.manager {
            manager.stop();
        }
        self.updates.workspaces = Some(WorkspacesState::default());
    }

    pub(super) fn refresh_workspaces(&mut self) {
        let outputs = self.output_names();
        if let Some(live) = &self.workspaces {
            self.updates.workspaces = Some(WorkspacesState {
                supported: Some(live.manager.is_some()),
                workspaces: live.book.snapshot(&outputs),
            });
        }
    }

    pub(super) fn commit_workspaces(&mut self) {
        if let Some(live) = &mut self.workspaces
            && std::mem::take(&mut live.commit_pending)
            && let Some(manager) = &live.manager
        {
            manager.commit();
        }
    }

    pub(super) fn workspaces_settled(&self) -> bool {
        self.workspaces.as_ref().is_some_and(|live| live.settled)
    }

    pub(super) fn knows_workspace(&self, id: &WorkspaceId) -> bool {
        self.workspaces.as_ref().is_some_and(|live| {
            live.book
                .key_of(id)
                .is_some_and(|key| live.handles.contains_key(&key))
        })
    }

    pub(super) fn activate_workspace(&mut self, id: &WorkspaceId) {
        let Some(live) = &mut self.workspaces else {
            return;
        };
        let handle = live.book.key_of(id).and_then(|key| live.handles.get(&key));
        if let Some(handle) = handle {
            handle.activate();
            live.commit_pending = true;
        } else {
            debug!(id = id.0, "no workspace by that id");
        }
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for Client {
    event_created_child!(Client, ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, ()),
    ]);

    fn event(
        state: &mut Self,
        _proxy: &ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.workspaces.count();
        match event {
            ext_workspace_manager_v1::Event::WorkspaceGroup { workspace_group } => {
                match &mut state.workspaces {
                    Some(live) => {
                        live.book.group_added(workspace_group.id());
                        live.groups.insert(workspace_group.id(), workspace_group);
                    }
                    None => workspace_group.destroy(),
                }
            }
            ext_workspace_manager_v1::Event::Workspace { workspace } => match &mut state.workspaces
            {
                Some(live) => {
                    live.book.workspace_added(workspace.id());
                    live.handles.insert(workspace.id(), workspace);
                }
                None => workspace.destroy(),
            },
            // the batch of changes since the last `done` is complete
            ext_workspace_manager_v1::Event::Done => {
                if let Some(live) = &mut state.workspaces {
                    live.settled = true;
                }
                state.refresh_workspaces();
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for Client {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.workspaces.count();
        let Some(live) = &mut state.workspaces else {
            return;
        };
        let key = proxy.id();
        match event {
            ext_workspace_group_handle_v1::Event::OutputEnter { output } => {
                if let Some(output) = output.data::<u32>() {
                    live.book.group_output_enter(&key, *output);
                }
            }
            ext_workspace_group_handle_v1::Event::OutputLeave { output } => {
                if let Some(output) = output.data::<u32>() {
                    live.book.group_output_leave(&key, *output);
                }
            }
            ext_workspace_group_handle_v1::Event::WorkspaceEnter { workspace } => {
                live.book.group_workspace_enter(&key, workspace.id());
            }
            ext_workspace_group_handle_v1::Event::WorkspaceLeave { workspace } => {
                live.book.group_workspace_leave(&key, &workspace.id());
            }
            ext_workspace_group_handle_v1::Event::Removed => {
                live.book.group_removed(&key);
                if let Some(group) = live.groups.remove(&key) {
                    group.destroy();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for Client {
    fn event(
        state: &mut Self,
        proxy: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.workspaces.count();
        let Some(live) = &mut state.workspaces else {
            return;
        };
        let key = proxy.id();
        match event {
            ext_workspace_handle_v1::Event::Id { id } => live.book.id(&key, id),
            ext_workspace_handle_v1::Event::Name { name } => live.book.name(&key, name),
            ext_workspace_handle_v1::Event::Coordinates { coordinates } => {
                live.book.coordinates(&key, &coordinates);
            }
            ext_workspace_handle_v1::Event::State { state: bits } => {
                let bits = match bits {
                    WEnum::Value(known) => known.bits(),
                    WEnum::Unknown(raw) => raw,
                };
                live.book.state(&key, bits);
            }
            ext_workspace_handle_v1::Event::Removed => {
                live.book.workspace_removed(&key);
                if let Some(handle) = live.handles.remove(&key) {
                    handle.destroy();
                }
            }
            _ => {}
        }
    }
}
