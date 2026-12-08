use super::Client;
use std::collections::HashMap;
use std::time::Instant;

use tracing::debug;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1;
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_v1::{
    self, ZwlrOutputConfigurationV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_head_v1::{
    self, AdaptiveSyncState, ZwlrOutputHeadV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::{
    self, ZwlrOutputManagerV1,
};
use wayland_protocols_wlr::output_management::v1::client::zwlr_output_mode_v1::{
    self, ZwlrOutputModeV1,
};

use crate::Command;
use crate::command::Ended;
use crate::outputs::{self, Plan, Step, Target, Transaction, Verdict};
use crate::state::OutputsState;

#[derive(Default)]
pub(super) struct LiveOutputs {
    manager: Option<ZwlrOutputManagerV1>,
    pub(super) xdg: Option<ZxdgOutputManagerV1>,
    heads: HashMap<ObjectId, ZwlrOutputHeadV1>,
    modes: HashMap<ObjectId, ZwlrOutputModeV1>,
    pub(super) book: outputs::Book<ObjectId>,
    staged: outputs::Staged,
    pub(super) transaction: Transaction<ObjectId>,
    /// The serial of the manager's last `done`.
    serial: Option<u32>,
    /// The serial the configuration out was made with.
    sent_serial: Option<u32>,
    config: Option<ZwlrOutputConfigurationV1>,
    /// A rollback that waits for the compositor's next `done`, because its outputs changed
    /// under the last attempt.
    deferred: Option<Step<ObjectId>>,
    /// The requests that came before the manager's first `done`, in order: the outputs aren't
    /// known yet, which a plan needs.
    waiting: Vec<Command>,
    pub(super) wanted: bool,
}

impl LiveOutputs {
    /// Whether the compositor has listed its heads.
    pub(super) fn listed(&self) -> bool {
        self.serial.is_some()
    }
}

impl Client {
    pub(super) fn start_outputs(&mut self) {
        let manager: Option<ZwlrOutputManagerV1> = self.globals.bind(&self.qh, 1..=4, ()).ok();
        let xdg: Option<ZxdgOutputManagerV1> = self.globals.bind(&self.qh, 1..=3, ()).ok();
        debug!(
            manager = manager.is_some(),
            xdg = xdg.is_some(),
            "managing outputs"
        );
        self.management = Some(LiveOutputs {
            manager,
            xdg,
            wanted: true,
            ..LiveOutputs::default()
        });
        let known: Vec<(u32, WlOutput)> = self
            .outputs
            .iter()
            .map(|(name, output)| (*name, output.proxy.clone()))
            .collect();
        for (name, proxy) in known {
            let xdg = self.xdg_output_of(&proxy, name);
            if let Some(output) = self.outputs.get_mut(&name) {
                output.xdg = xdg;
            }
        }
        self.refresh_management();
    }

    /// Nothing wants the outputs any more: they go now, or when the change in flight is settled.
    pub(super) fn release_outputs_demand(&mut self) {
        let Some(live) = &mut self.management else {
            return;
        };
        live.wanted = false;
        if !live.transaction.busy() {
            self.stop_outputs();
        }
    }

    fn stop_outputs(&mut self) {
        let Some(live) = self.management.take() else {
            return;
        };
        if let Some(config) = live.config {
            config.destroy();
        }
        for mode in live.modes.into_values() {
            if mode.version() >= 3 {
                mode.release();
            }
        }
        for head in live.heads.into_values() {
            if head.version() >= 3 {
                head.release();
            }
        }
        if let Some(manager) = live.manager {
            manager.stop();
        }
        if let Some(xdg) = live.xdg {
            xdg.destroy();
        }
        for output in self.outputs.values_mut() {
            if let Some(xdg) = output.xdg.take() {
                xdg.destroy();
            }
            output.logical = None;
        }
        self.updates.outputs = Some(OutputsState::default());
    }

    pub(super) fn refresh_management(&mut self) {
        let logical: HashMap<String, ((i32, i32), f64)> = self
            .outputs
            .values()
            .filter_map(|output| Some((output.name.clone()?, output.logical?)))
            .collect();
        if let Some(live) = &mut self.management {
            // heads that have not been announced complete are not shown
            let mut state = OutputsState {
                supported: Some(live.manager.is_some()),
                heads: if live.serial.is_some() {
                    live.book.snapshot(&logical)
                } else {
                    Vec::new()
                },
                staged: !live.staged.is_empty(),
                ..OutputsState::default()
            };
            let wall = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            live.transaction.fill(&mut state, Instant::now(), wall);
            self.updates.outputs = Some(state);
        }
        if let Some(live) = &mut self.management {
            self.ended.extend(live.transaction.take_ended());
        }
    }

    /// Sends what the transaction asks for next. A rollback that was cancelled waits for the next
    /// `done` when the outputs hadn't changed yet as far as this connection has heard.
    pub(super) fn run(&mut self, send: Option<Step<ObjectId>>, after_cancel: bool) {
        let Some(send) = send else {
            self.refresh_management();
            return;
        };
        if let Some(live) = &mut self.management
            && after_cancel
            && live.serial == live.sent_serial
        {
            live.deferred = Some(send);
        } else {
            self.transmit(send);
        }
        self.refresh_management();
    }

    fn transmit(&mut self, send: Step<ObjectId>) {
        let Some(live) = &mut self.management else {
            return;
        };
        let (plan, test) = match send {
            Step::Test(plan) => (plan, true),
            Step::Apply(plan) => (plan, false),
            Step::Restore(previous) => (live.book.restoring(&previous), false),
        };
        let (Some(manager), Some(serial)) = (&live.manager, live.serial) else {
            let next = live.transaction.verdict(Verdict::Failed, Instant::now());
            debug_assert!(
                next.is_none(),
                "a failed verdict sends nothing before a restore"
            );
            return;
        };
        let config = manager.create_configuration(serial, &self.qh, ());
        send_plan(&config, &plan, &live.heads, &live.modes, &self.qh);
        if test {
            config.test();
        } else {
            config.apply();
        }
        live.sent_serial = Some(serial);
        live.config = Some(config);
    }

    fn configuration_answered(&mut self, verdict: Verdict) {
        let Some(live) = &mut self.management else {
            return;
        };
        if let Some(config) = live.config.take() {
            config.destroy();
        }
        let send = live.transaction.verdict(verdict, Instant::now());
        if live
            .transaction
            .peek_ended()
            .iter()
            .any(|ended| matches!(ended, Ended::Apply(Ok(()))))
        {
            live.staged.clear();
        }
        self.run(send, verdict == Verdict::Cancelled);
        self.stop_outputs_if_unwanted();
    }

    /// Whether nothing is staged or out: a bind the service kept for a change can go.
    pub(crate) fn outputs_idle(&self) -> bool {
        self.management.as_ref().is_none_or(|live| {
            live.staged.is_empty() && live.waiting.is_empty() && !live.transaction.busy()
        })
    }

    fn stop_outputs_if_unwanted(&mut self) {
        if self
            .management
            .as_ref()
            .is_some_and(|live| !live.wanted && !live.transaction.busy())
        {
            self.stop_outputs();
        }
    }

    pub(super) fn output_command(&mut self, command: &Command) {
        // the service binds the outputs before it sends a change
        let Some(live) = &mut self.management else {
            return;
        };
        if live.serial.is_none() {
            live.waiting.push(command.clone());
            return;
        }
        let send = match command {
            Command::SetOutput { id, change } => {
                live.staged.stage(id.clone(), change.clone());
                None
            }
            Command::DiscardOutputs => {
                live.staged.clear();
                None
            }
            Command::TestOutputs => live.transaction.test(live.book.plan(&live.staged)),
            Command::ApplyOutputs { confirm_within } => {
                let plan = live.book.plan(&live.staged);
                let previous = live.book.current_plan();
                live.transaction.apply(plan, previous, *confirm_within)
            }
            Command::ConfirmOutputs => {
                live.transaction.confirm();
                None
            }
            Command::RevertOutputs => live.transaction.revert(),
            _ => return,
        };
        self.run(send, false);
        self.stop_outputs_if_unwanted();
    }
}

#[expect(
    clippy::mutable_key_type,
    reason = "an ObjectId hashes and compares by the protocol id; the flag that makes it look mutable is outside both"
)]
/// Describes `plan` to the compositor in `config`: every head enabled with its properties, or
/// disabled.
fn send_plan(
    config: &ZwlrOutputConfigurationV1,
    plan: &Plan<ObjectId>,
    heads: &HashMap<ObjectId, ZwlrOutputHeadV1>,
    modes: &HashMap<ObjectId, ZwlrOutputModeV1>,
    qh: &QueueHandle<Client>,
) {
    for (key, target) in &plan.heads {
        let Some(head) = heads.get(key) else {
            continue;
        };
        match target {
            Target::Disabled => config.disable_head(head),
            Target::Enabled {
                mode,
                position,
                transform,
                scale,
                adaptive_sync,
            } => {
                let setting = config.enable_head(head, qh, ());
                if let Some(mode) = mode.as_ref().and_then(|key| modes.get(key)) {
                    setting.set_mode(mode);
                }
                setting.set_position(position.0, position.1);
                setting.set_transform(wire_transform(*transform));
                setting.set_scale(*scale);
                if let Some(on) = adaptive_sync
                    && head.version() >= 4
                {
                    setting.set_adaptive_sync(if *on {
                        AdaptiveSyncState::Enabled
                    } else {
                        AdaptiveSyncState::Disabled
                    });
                }
            }
        }
    }
}

fn wire_transform(transform: crate::state::Transform) -> wl_output::Transform {
    match outputs::transform_to_wire(transform) {
        1 => wl_output::Transform::_90,
        2 => wl_output::Transform::_180,
        3 => wl_output::Transform::_270,
        4 => wl_output::Transform::Flipped,
        5 => wl_output::Transform::Flipped90,
        6 => wl_output::Transform::Flipped180,
        7 => wl_output::Transform::Flipped270,
        _ => wl_output::Transform::Normal,
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for Client {
    event_created_child!(Client, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);

    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.outputs.count();
        match event {
            zwlr_output_manager_v1::Event::Head { head } => match &mut state.management {
                Some(live) => {
                    live.book.head_added(head.id());
                    live.heads.insert(head.id(), head);
                }
                None => {
                    if head.version() >= 3 {
                        head.release();
                    }
                }
            },
            zwlr_output_manager_v1::Event::Done { serial } => {
                let Some(live) = &mut state.management else {
                    return;
                };
                live.serial = Some(serial);
                let waiting = std::mem::take(&mut live.waiting);
                let deferred = live.deferred.take();
                if let Some(send) = deferred {
                    state.transmit(send);
                }
                for command in &waiting {
                    state.output_command(command);
                }
                state.refresh_management();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputHeadV1, ()> for Client {
    event_created_child!(Client, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);

    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.outputs.count();
        let Some(live) = &mut state.management else {
            return;
        };
        let key = proxy.id();
        match event {
            zwlr_output_head_v1::Event::Name { name } => live.book.name(&key, name),
            zwlr_output_head_v1::Event::Description { description } => {
                live.book.description(&key, description);
            }
            zwlr_output_head_v1::Event::Make { make } => live.book.make(&key, make),
            zwlr_output_head_v1::Event::Model { model } => live.book.model(&key, model),
            zwlr_output_head_v1::Event::SerialNumber { serial_number } => {
                live.book.serial(&key, serial_number);
            }
            zwlr_output_head_v1::Event::Mode { mode } => {
                live.book.mode_added(&key, mode.id());
                live.modes.insert(mode.id(), mode);
            }
            zwlr_output_head_v1::Event::Enabled { enabled } => {
                live.book.enabled(&key, enabled != 0);
            }
            zwlr_output_head_v1::Event::CurrentMode { mode } => {
                live.book.current_mode(&key, mode.id());
            }
            zwlr_output_head_v1::Event::Position { x, y } => live.book.position(&key, x, y),
            zwlr_output_head_v1::Event::Transform { transform } => {
                let raw = match transform {
                    WEnum::Value(known) => known as u32,
                    WEnum::Unknown(raw) => raw,
                };
                live.book.transform(&key, raw);
            }
            zwlr_output_head_v1::Event::Scale { scale } => live.book.scale(&key, scale),
            zwlr_output_head_v1::Event::AdaptiveSync { state: sync } => {
                live.book
                    .adaptive_sync(&key, sync == WEnum::Value(AdaptiveSyncState::Enabled));
            }
            zwlr_output_head_v1::Event::Finished => {
                live.book.head_finished(&key);
                if let Some(head) = live.heads.remove(&key)
                    && head.version() >= 3
                {
                    head.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputModeV1, ()> for Client {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.outputs.count();
        let Some(live) = &mut state.management else {
            return;
        };
        let key = proxy.id();
        match event {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                live.book.mode_size(&key, width, height);
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => {
                live.book.mode_refresh(&key, refresh);
            }
            zwlr_output_mode_v1::Event::Preferred => live.book.mode_preferred(&key),
            zwlr_output_mode_v1::Event::Finished => {
                live.book.mode_finished(&key);
                if let Some(mode) = live.modes.remove(&key)
                    && mode.version() >= 3
                {
                    mode.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for Client {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.outputs.count();
        let verdict = match event {
            zwlr_output_configuration_v1::Event::Succeeded => Verdict::Succeeded,
            zwlr_output_configuration_v1::Event::Failed => Verdict::Failed,
            zwlr_output_configuration_v1::Event::Cancelled => Verdict::Cancelled,
            _ => return,
        };
        // only the answer of the configuration that is out is the transaction's verdict
        let current = state
            .management
            .as_ref()
            .and_then(|live| live.config.as_ref())
            .is_some_and(|config| config.id() == proxy.id());
        if !current {
            proxy.destroy();
            return;
        }
        state.configuration_answered(verdict);
    }
}

wayland_client::delegate_noop!(Client: ignore ZwlrOutputConfigurationHeadV1);
