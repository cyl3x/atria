use super::Client;
use std::collections::HashMap;

use tracing::debug;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};

use crate::state::{ToplevelId, ToplevelsState};
use crate::toplevels::{self, Bound, Flags};

#[derive(Default)]
pub(super) struct LiveToplevels {
    pub(super) list: Option<ExtForeignToplevelListV1>,
    pub(super) manager: Option<ZwlrForeignToplevelManagerV1>,
    pub(super) list_handles: HashMap<ObjectId, ExtForeignToplevelHandleV1>,
    pub(super) manager_handles: HashMap<ObjectId, ZwlrForeignToplevelHandleV1>,
    pub(super) book: toplevels::Book<ObjectId>,
    /// Whether the windows are published whole, or only the focused one's output.
    pub(super) listed: bool,
    /// Whether the compositor has sent the windows it had when they were bound: a round trip
    /// after the bind has come back.
    pub(super) settled: bool,
}

impl LiveToplevels {
    pub(super) fn bound(&self) -> Bound {
        Bound {
            ext: self.list.is_some(),
            wlr: self.manager.is_some(),
        }
    }
}

impl Client {
    pub(super) fn start_toplevels(&mut self) {
        let list = self.globals.bind(&self.qh, 1..=1, ()).ok();
        let manager = self.globals.bind(&self.qh, 1..=3, ()).ok();
        debug!(
            list = list.is_some(),
            manager = manager.is_some(),
            "watching windows"
        );
        let nothing_to_wait_for = list.is_none() && manager.is_none();
        self.toplevels = Some(LiveToplevels {
            list,
            manager,
            settled: nothing_to_wait_for,
            ..LiveToplevels::default()
        });
        self.sync_toplevels();
        self.refresh_toplevels();
    }

    pub(super) fn stop_toplevels(&mut self) {
        let Some(live) = self.toplevels.take() else {
            return;
        };
        for handle in live.list_handles.into_values() {
            handle.destroy();
        }
        for handle in live.manager_handles.into_values() {
            handle.destroy();
        }
        if let Some(list) = live.list {
            list.stop();
        }
        if let Some(manager) = live.manager {
            manager.stop();
        }
        self.updates.toplevels = Some(ToplevelsState::default());
    }

    /// Publishes the windows whole, or only what the workspaces need of them.
    pub(super) fn list_toplevels(&mut self, listed: bool) {
        if let Some(live) = &mut self.toplevels
            && live.listed != listed
        {
            live.listed = listed;
            self.refresh_toplevels();
        }
    }

    pub(super) fn refresh_toplevels(&mut self) {
        let outputs = self.output_names();
        if let Some(live) = &self.toplevels {
            let bound = live.bound();
            let toplevels = live.book.snapshot(bound, &outputs);
            self.updates.toplevels = Some(ToplevelsState {
                supported: Some(bound.ext || bound.wlr),
                identified: bound.ext,
                focused_output: toplevels
                    .iter()
                    .find(|window| window.activated)
                    .and_then(|window| window.output.clone()),
                toplevels: if live.listed { toplevels } else { Vec::new() },
            });
        }
    }

    /// Asks for a round trip: the compositor answers after the windows it sends on the bind.
    fn sync_toplevels(&self) {
        if let Some(backend) = self.globals.registry().backend().upgrade() {
            Connection::from_backend(backend)
                .display()
                .sync(&self.qh, Synced::Toplevels);
        }
    }

    /// Whether a window that isn't known by now never will be.
    pub(super) fn toplevels_settled(&self) -> bool {
        self.toplevels.as_ref().is_some_and(|live| live.settled)
    }

    pub(super) fn knows_toplevel(&self, id: &ToplevelId) -> bool {
        self.toplevels.as_ref().is_some_and(|live| {
            live.book
                .wlr_key(id, live.bound())
                .is_some_and(|key| live.manager_handles.contains_key(&key))
        }) && self.seat.is_some()
    }

    pub(super) fn control(
        &self,
        id: &ToplevelId,
        act: impl FnOnce(&ZwlrForeignToplevelHandleV1, &WlSeat),
    ) {
        let Some(live) = &self.toplevels else {
            return;
        };
        let handle = live
            .book
            .wlr_key(id, live.bound())
            .and_then(|key| live.manager_handles.get(&key));
        if let (Some(handle), Some(seat)) = (handle, &self.seat) {
            act(handle, seat);
        } else {
            debug!(id = id.0, "no window to control by that id");
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Client {
    event_created_child!(Client, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);

    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.toplevels.count();
        match event {
            ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } => {
                match &mut state.toplevels {
                    Some(live) => {
                        live.book.ext_added(toplevel.id());
                        live.list_handles.insert(toplevel.id(), toplevel);
                    }
                    None => toplevel.destroy(),
                }
            }
            ext_foreign_toplevel_list_v1::Event::Finished => proxy.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for Client {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.toplevels.count();
        let Some(live) = &mut state.toplevels else {
            return;
        };
        let key = proxy.id();
        match event {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                live.book.ext_identifier(&key, identifier);
            }
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                live.book.ext_app_id(&key, app_id);
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => {
                live.book.ext_title(&key, title);
            }
            ext_foreign_toplevel_handle_v1::Event::Done => {
                live.book.ext_done(&key);
                state.refresh_toplevels();
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                live.book.ext_closed(&key);
                if let Some(handle) = live.list_handles.remove(&key) {
                    handle.destroy();
                }
                state.refresh_toplevels();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for Client {
    event_created_child!(Client, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);

    fn event(
        state: &mut Self,
        _proxy: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.toplevels.count();
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            match &mut state.toplevels {
                Some(live) => {
                    live.book.wlr_added(toplevel.id());
                    live.manager_handles.insert(toplevel.id(), toplevel);
                }
                None => toplevel.destroy(),
            }
        }
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for Client {
    fn event(
        state: &mut Self,
        proxy: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.toplevels.count();
        let Some(live) = &mut state.toplevels else {
            return;
        };
        let key = proxy.id();
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                live.book.wlr_title(&key, title);
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                live.book.wlr_app_id(&key, app_id);
            }
            zwlr_foreign_toplevel_handle_v1::Event::OutputEnter { output } => {
                if let Some(output) = output.data::<u32>() {
                    live.book.wlr_output_enter(&key, *output);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::OutputLeave { output } => {
                if let Some(output) = output.data::<u32>() {
                    live.book.wlr_output_leave(&key, *output);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state: states } => {
                live.book.wlr_state(&key, flags(&states));
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                live.book.wlr_done(&key);
                state.refresh_toplevels();
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                live.book.wlr_closed(&key);
                if let Some(handle) = live.manager_handles.remove(&key) {
                    handle.destroy();
                }
                state.refresh_toplevels();
            }
            _ => {}
        }
    }
}

/// The state array's entries are native-endian `u32`s of `zwlr_foreign_toplevel_handle_v1.state`.
fn flags(states: &[u8]) -> Flags {
    let mut flags = Flags::default();
    for entry in states.as_chunks::<4>().0 {
        match u32::from_ne_bytes(*entry) {
            0 => flags.maximized = true,
            1 => flags.minimized = true,
            2 => flags.activated = true,
            3 => flags.fullscreen = true,
            _ => {}
        }
    }
    flags
}

/// What a `wl_display.sync` was asked for.
#[derive(Debug, Clone, Copy)]
pub(super) enum Synced {
    Toplevels,
}

impl Dispatch<WlCallback, Synced> for Client {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        synced: &Synced,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.toplevels.count();
        match synced {
            Synced::Toplevels => {
                if let Some(live) = &mut state.toplevels {
                    live.settled = true;
                }
            }
        }
    }
}
