use super::{Client, LiveOutputs};

use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};

use crate::toplevels::OutputNames;

/// An output the compositor has, bound for its name.
#[derive(Debug)]
pub(super) struct Output {
    pub(super) proxy: WlOutput,
    /// `None` until the compositor says.
    pub(super) name: Option<String>,
    pub(super) xdg: Option<ZxdgOutputV1>,
    /// The size and the head scale it was sent for.
    pub(super) logical: Option<((i32, i32), f64)>,
}

impl Output {
    /// Lets the compositor free what it holds for this output.
    pub(super) fn release(self) {
        if let Some(xdg) = self.xdg {
            xdg.destroy();
        }
        if self.proxy.version() >= 3 {
            self.proxy.release();
        }
    }
}

impl Client {
    pub(super) fn bind_outputs(&mut self) {
        let names: Vec<(u32, u32)> = self.globals.contents().with_list(|list| {
            list.iter()
                .filter(|global| global.interface == WlOutput::interface().name)
                .map(|global| (global.name, global.version))
                .collect()
        });
        for (name, version) in names {
            self.bind_output(&self.globals.registry().clone(), name, version);
        }
    }

    pub(super) fn bind_output(&mut self, registry: &WlRegistry, name: u32, version: u32) {
        if self.outputs.contains_key(&name) {
            return;
        }
        let proxy = registry.bind::<WlOutput, _, _>(name, version.min(4), &self.qh, name);
        let xdg = self.xdg_output_of(&proxy, name);
        self.outputs.insert(
            name,
            Output {
                proxy,
                name: None,
                xdg,
                logical: None,
            },
        );
    }

    pub(super) fn xdg_output_of(&self, proxy: &WlOutput, name: u32) -> Option<ZxdgOutputV1> {
        let manager = self.outputs_live()?.xdg.as_ref()?;
        Some(manager.get_xdg_output(proxy, &self.qh, name))
    }

    fn outputs_live(&self) -> Option<&LiveOutputs> {
        self.management.as_ref()
    }

    pub(super) fn release_outputs(&mut self) {
        for (_, output) in self.outputs.drain() {
            output.release();
        }
    }

    pub(super) fn output_names(&self) -> OutputNames {
        self.outputs
            .iter()
            .filter_map(|(name, output)| Some((*name, output.name.clone()?)))
            .collect()
    }
}

impl Dispatch<WlOutput, u32> for Client {
    fn event(
        state: &mut Self,
        _proxy: &WlOutput,
        event: wl_output::Event,
        name: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.outputs.count();
        if let wl_output::Event::Name { name: output_name } = event
            && let Some(output) = state.outputs.get_mut(name)
        {
            output.name = Some(output_name);
            state.refresh_toplevels();
            state.refresh_workspaces();
            state.refresh_management();
            state.sync_gamma();
        }
    }
}

wayland_client::delegate_noop!(Client: ignore ZxdgOutputManagerV1);

impl Dispatch<ZxdgOutputV1, u32> for Client {
    fn event(
        state: &mut Self,
        _proxy: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        name: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.outputs.count();
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event {
            let scale = state
                .outputs
                .get(name)
                .and_then(|output| output.name.as_deref())
                .zip(state.management.as_ref())
                .and_then(|(output_name, live)| live.book.scale_of(output_name));
            if let (Some(scale), Some(output)) = (scale, state.outputs.get_mut(name)) {
                output.logical = Some(((width, height), scale));
            }
            state.refresh_management();
        }
    }
}
