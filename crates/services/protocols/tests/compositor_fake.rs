//! The protocols service against a fake compositor that speaks the protocols of `client.rs`
//! (output management, both foreign toplevel protocols, workspaces and idle) and does what sway
//! never does: a handle closed before its first `done`, a manager that finishes on its own, flags
//! nobody knows, a head that goes while a configuration is out, a configuration that is cancelled.
//! The assertions are on the states the service publishes and on the requests the compositor
//! sees; the real sway of the headless session covers what sway does (`tests/headless.rs`).

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

#[path = "fake/mod.rs"]
mod fake;

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use atria_core::definition::AttemptValue;
use atria_protocols::view::{capture, outputs};
use atria_protocols::{
    CaptureFailureReason, ModeId, OutputChange, OutputFailureReason, OutputId, OutputStatus,
    Region, WorkspaceId,
};
use fake::{Base, Command, OutputName, Started, child, until};
use tempfile::TempDir;
use tokio::task::LocalSet;
use wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::idle_notify::v1::server::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::{self, ExtIdleNotifierV1},
};
use wayland_protocols::ext::workspace::v1::server::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use wayland_protocols_wlr::output_management::v1::server::{
    zwlr_output_configuration_head_v1::{self, ZwlrOutputConfigurationHeadV1},
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};
use wayland_server::backend::{ClientId, GlobalId};
use wayland_server::protocol::wl_output::{Transform, WlOutput};
use wayland_server::protocol::wl_seat::WlSeat;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

const A: &str = "FAKE-A";
const B: &str = "FAKE-B";

/// `ext_workspace_handle_v1.state`'s bits, and one the service doesn't know.
const WORKSPACE_ACTIVE: u32 = 1;
const WORKSPACE_URGENT: u32 = 2;
const WORKSPACE_HIDDEN: u32 = 4;
const WORKSPACE_UNKNOWN: u32 = 0x80;

/// `zwlr_foreign_toplevel_handle_v1.state`'s values.
const MAXIMIZED: u32 = 0;
const MINIMIZED: u32 = 1;
const ACTIVATED: u32 = 2;
const FULLSCREEN: u32 = 3;

/// What the compositor saw a client send it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    /// A configuration tested or applied: with which serial, and how many heads it enabled and
    /// disabled.
    Configuration {
        apply: bool,
        serial: u32,
        enabled: usize,
        disabled: usize,
    },
    IdleCreated(u32),
    IdleDestroyed(u32),
    /// A request without arguments of interest: `object.request`.
    Request(&'static str),
}

/// How the compositor answers the next configuration it is given.
#[derive(Debug, Clone, Copy)]
enum Answer {
    Succeed,
    Fail,
    Cancel,
}

/// A global the compositor advertises, to be advertised and withdrawn while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Proto {
    Output(&'static str),
    Seat,
    Outputs,
    ExtToplevels,
    WlrToplevels,
    Workspaces,
    Idle,
}

/// The serial, enabled and disabled counts of a configuration.
type ConfigData = Mutex<(u32, usize, usize)>;

#[derive(Default)]
struct Compositor {
    seen: Vec<Seen>,
    globals: HashMap<Proto, GlobalId>,
    serial: u32,
    /// The answers to the next configurations; one given without an answer is held.
    answers: VecDeque<Answer>,
    held: Vec<ZwlrOutputConfigurationV1>,
    /// Whether a manager that is told to stop says `finished`; a compositor may have said it
    /// already, or have it still in flight.
    finish_on_stop: bool,
    output_managers: Vec<ZwlrOutputManagerV1>,
    ext_lists: Vec<ExtForeignToplevelListV1>,
    wlr_managers: Vec<ZwlrForeignToplevelManagerV1>,
    workspace_managers: Vec<ExtWorkspaceManagerV1>,
    /// Windows the compositor announces as soon as a client binds the window managers: an
    /// identifier, an application id and a title.
    preload: Vec<(String, String, String)>,
    notifiers: Vec<ExtIdleNotifierV1>,
    notifications: Vec<(u32, ExtIdleNotificationV1)>,
}

type State = Base<Compositor>;
type Fake = fake::Fake<Compositor>;

/// The newest of a client's managers that is still connected.
fn latest<R: Resource + Clone>(list: &[R]) -> R {
    list.iter()
        .rev()
        .find(|resource| resource.is_alive())
        .expect("a bound manager")
        .clone()
}

fn words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect()
}

impl State {
    fn advertise(&mut self, handle: &DisplayHandle, proto: Proto) {
        let id = match proto {
            Proto::Output(name) => {
                handle.create_global::<State, WlOutput, _>(4, OutputName(name.into()))
            }
            Proto::Seat => handle.create_global::<State, WlSeat, ()>(1, ()),
            Proto::Outputs => handle.create_global::<State, ZwlrOutputManagerV1, ()>(4, ()),
            Proto::ExtToplevels => {
                handle.create_global::<State, ExtForeignToplevelListV1, ()>(1, ())
            }
            Proto::WlrToplevels => {
                handle.create_global::<State, ZwlrForeignToplevelManagerV1, ()>(3, ())
            }
            Proto::Workspaces => handle.create_global::<State, ExtWorkspaceManagerV1, ()>(1, ()),
            Proto::Idle => handle.create_global::<State, ExtIdleNotifierV1, ()>(2, ()),
        };
        self.inner.globals.insert(proto, id);
    }

    fn withdraw(&mut self, handle: &DisplayHandle, proto: Proto) {
        if let Some(id) = self.inner.globals.remove(&proto) {
            handle.remove_global::<State>(id);
        }
    }

    /// Whether a client has what `proto` names bound now.
    fn bound(&self, proto: Proto) -> bool {
        let inner = &self.inner;
        match proto {
            Proto::Output(name) => self
                .outputs
                .iter()
                .any(|(held, output)| held == name && output.is_alive()),
            Proto::Seat => self.seats.iter().any(Resource::is_alive),
            Proto::Outputs => inner.output_managers.iter().any(Resource::is_alive),
            Proto::ExtToplevels => inner.ext_lists.iter().any(Resource::is_alive),
            Proto::WlrToplevels => inner.wlr_managers.iter().any(Resource::is_alive),
            Proto::Workspaces => inner.workspace_managers.iter().any(Resource::is_alive),
            Proto::Idle => inner.notifiers.iter().any(Resource::is_alive),
        }
    }

    /// A head announced with its modes, the first of them preferred and current. Nothing is
    /// complete until [`output_done`](Self::output_done).
    fn head(
        &mut self,
        handle: &DisplayHandle,
        name: &str,
        modes: &[(i32, i32, i32)],
    ) -> (ZwlrOutputHeadV1, Vec<ZwlrOutputModeV1>) {
        let manager = latest(&self.inner.output_managers);
        let head: ZwlrOutputHeadV1 = child::<_, _, State>(handle, &manager, ());
        manager.head(&head);
        head.name(name.into());
        head.description(format!("{name} monitor"));
        head.make("Fake".into());
        head.model("M1".into());
        let made: Vec<ZwlrOutputModeV1> = modes
            .iter()
            .map(|&(width, height, refresh)| {
                let mode: ZwlrOutputModeV1 = child::<_, _, State>(handle, &head, ());
                head.mode(&mode);
                mode.size(width, height);
                mode.refresh(refresh);
                mode
            })
            .collect();
        head.enabled(1);
        if let Some(first) = made.first() {
            first.preferred();
            head.current_mode(first);
        }
        head.position(0, 0);
        head.transform(Transform::Normal);
        head.scale(1.0);
        (head, made)
    }

    /// The batch of changes since the last `done` is complete, under a new serial.
    fn output_done(&mut self) -> u32 {
        self.inner.serial += 1;
        latest(&self.inner.output_managers).done(self.inner.serial);
        self.inner.serial
    }

    fn answer(config: &ZwlrOutputConfigurationV1, answer: Answer) {
        match answer {
            Answer::Succeed => config.succeeded(),
            Answer::Fail => config.failed(),
            Answer::Cancel => config.cancelled(),
        }
    }

    /// Answers the configuration that was given without an answer.
    fn answer_held(&mut self, answer: Answer) {
        let config = self.inner.held.pop().expect("a held configuration");
        Self::answer(&config, answer);
    }

    fn ext_window(
        &mut self,
        handle: &DisplayHandle,
        identifier: &str,
        app_id: &str,
        title: &str,
        done: bool,
    ) -> ExtForeignToplevelHandleV1 {
        let list = latest(&self.inner.ext_lists);
        let window: ExtForeignToplevelHandleV1 = child::<_, _, State>(handle, &list, ());
        list.toplevel(&window);
        window.identifier(identifier.into());
        window.app_id(app_id.into());
        window.title(title.into());
        if done {
            window.done();
        }
        window
    }

    fn wlr_window(
        &mut self,
        handle: &DisplayHandle,
        app_id: &str,
        title: &str,
        states: Vec<u8>,
        output: Option<&str>,
        done: bool,
    ) -> ZwlrForeignToplevelHandleV1 {
        let manager = latest(&self.inner.wlr_managers);
        let window: ZwlrForeignToplevelHandleV1 = child::<_, _, State>(handle, &manager, ());
        manager.toplevel(&window);
        window.title(title.into());
        window.app_id(app_id.into());
        if let Some(output) = output.and_then(|name| self.output_of(name, &window)) {
            window.output_enter(&output);
        }
        window.state(states);
        if done {
            window.done();
        }
        window
    }

    /// A window both protocols announce, complete.
    fn window(
        &mut self,
        handle: &DisplayHandle,
        identifier: &str,
        app_id: &str,
        title: &str,
        states: &[u32],
    ) -> (ExtForeignToplevelHandleV1, ZwlrForeignToplevelHandleV1) {
        let ext = self.ext_window(handle, identifier, app_id, title, true);
        let wlr = self.wlr_window(handle, app_id, title, words(states), Some(A), true);
        (ext, wlr)
    }

    fn group(&mut self, handle: &DisplayHandle, output: Option<&str>) -> ExtWorkspaceGroupHandleV1 {
        let manager = latest(&self.inner.workspace_managers);
        let group: ExtWorkspaceGroupHandleV1 = child::<_, _, State>(handle, &manager, ());
        manager.workspace_group(&group);
        if let Some(output) = output.and_then(|name| self.output_of(name, &group)) {
            group.output_enter(&output);
        }
        group
    }

    fn workspace(
        &mut self,
        handle: &DisplayHandle,
        id: Option<&str>,
        name: &str,
        bits: u32,
        group: Option<&ExtWorkspaceGroupHandleV1>,
    ) -> ExtWorkspaceHandleV1 {
        let manager = latest(&self.inner.workspace_managers);
        let workspace: ExtWorkspaceHandleV1 = child::<_, _, State>(handle, &manager, ());
        manager.workspace(&workspace);
        if let Some(id) = id {
            workspace.id(id.into());
        }
        workspace.name(name.into());
        workspace.state(ext_workspace_handle_v1::State::from_bits_retain(bits));
        if let Some(group) = group {
            group.workspace_enter(&workspace);
        }
        workspace
    }

    fn workspaces_done(&mut self) {
        latest(&self.inner.workspace_managers).done();
    }

    fn configured(&mut self, config: &ZwlrOutputConfigurationV1, data: &ConfigData, apply: bool) {
        let (serial, enabled, disabled) = *data.lock().unwrap();
        self.inner.seen.push(Seen::Configuration {
            apply,
            serial,
            enabled,
            disabled,
        });
        match self.inner.answers.pop_front() {
            Some(answer) => Self::answer(config, answer),
            None => self.inner.held.push(config.clone()),
        }
    }
}

impl GlobalDispatch<ZwlrOutputManagerV1, ()> for State {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        state.inner.output_managers.push(init.init(resource, ()));
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                init.init(id, Mutex::new((serial, 0, 0)));
            }
            zwlr_output_manager_v1::Request::Stop => {
                state.inner.seen.push(Seen::Request("outputs.stop"));
                if state.inner.finish_on_stop {
                    manager.finished();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ConfigData> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        config: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        data: &ConfigData,
        _handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_configuration_v1::Request::EnableHead { id, .. } => {
                init.init(id, ());
                data.lock().unwrap().1 += 1;
            }
            zwlr_output_configuration_v1::Request::DisableHead { .. } => {
                data.lock().unwrap().2 += 1;
            }
            zwlr_output_configuration_v1::Request::Test => state.configured(config, data, false),
            zwlr_output_configuration_v1::Request::Apply => state.configured(config, data, true),
            zwlr_output_configuration_v1::Request::Destroy => {
                state.inner.held.retain(|held| held != config);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _head: &ZwlrOutputConfigurationHeadV1,
        _request: zwlr_output_configuration_head_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputHeadV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _head: &ZwlrOutputHeadV1,
        _request: zwlr_output_head_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputModeV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _mode: &ZwlrOutputModeV1,
        _request: zwlr_output_mode_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ExtForeignToplevelListV1, ()> for State {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelListV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        state.inner.ext_lists.push(init.init(resource, ()));
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        list: &ExtForeignToplevelListV1,
        request: ext_foreign_toplevel_list_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Request::Stop = request {
            state.inner.seen.push(Seen::Request("ext_list.stop"));
            if state.inner.finish_on_stop {
                list.finished();
            }
        }
    }
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _window: &ExtForeignToplevelHandleV1,
        request: ext_foreign_toplevel_handle_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_handle_v1::Request::Destroy = request {
            state.inner.seen.push(Seen::Request("ext_handle.destroy"));
        }
    }
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        state.inner.wlr_managers.push(init.init(resource, ()));
        for (identifier, app_id, title) in std::mem::take(&mut state.inner.preload) {
            state.window(handle, &identifier, &app_id, &title, &[]);
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state.inner.seen.push(Seen::Request("wlr_manager.stop"));
            if state.inner.finish_on_stop {
                manager.finished();
            }
        }
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _window: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_foreign_toplevel_handle_v1::Request::Destroy => {
                state.inner.seen.push(Seen::Request("wlr_handle.destroy"));
            }
            zwlr_foreign_toplevel_handle_v1::Request::Activate { .. } => {
                state.inner.seen.push(Seen::Request("wlr_handle.activate"));
            }
            zwlr_foreign_toplevel_handle_v1::Request::Close => {
                state.inner.seen.push(Seen::Request("wlr_handle.close"));
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMinimized => {
                state
                    .inner
                    .seen
                    .push(Seen::Request("wlr_handle.set_minimized"));
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMinimized => {
                state
                    .inner
                    .seen
                    .push(Seen::Request("wlr_handle.unset_minimized"));
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetFullscreen { .. } => {
                state
                    .inner
                    .seen
                    .push(Seen::Request("wlr_handle.set_fullscreen"));
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetFullscreen => {
                state
                    .inner
                    .seen
                    .push(Seen::Request("wlr_handle.unset_fullscreen"));
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<ExtWorkspaceManagerV1, ()> for State {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        state.inner.workspace_managers.push(init.init(resource, ()));
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                state.inner.seen.push(Seen::Request("workspace.commit"));
            }
            ext_workspace_manager_v1::Request::Stop => {
                state.inner.seen.push(Seen::Request("workspaces.stop"));
                if state.inner.finish_on_stop {
                    manager.finished();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _group: &ExtWorkspaceGroupHandleV1,
        request: ext_workspace_group_handle_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        if let ext_workspace_group_handle_v1::Request::Destroy = request {
            state.inner.seen.push(Seen::Request("group.destroy"));
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _workspace: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_handle_v1::Request::Destroy => {
                state.inner.seen.push(Seen::Request("workspace.destroy"));
            }
            ext_workspace_handle_v1::Request::Activate => {
                state.inner.seen.push(Seen::Request("workspace.activate"));
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<ExtIdleNotifierV1, ()> for State {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtIdleNotifierV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        state.inner.notifiers.push(init.init(resource, ()));
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _notifier: &ExtIdleNotifierV1,
        request: ext_idle_notifier_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let ext_idle_notifier_v1::Request::GetIdleNotification { id, timeout, .. } = request {
            let notification = init.init(id, timeout);
            state.inner.notifications.push((timeout, notification));
            state.inner.seen.push(Seen::IdleCreated(timeout));
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, u32> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _notification: &ExtIdleNotificationV1,
        _request: ext_idle_notification_v1::Request,
        _timeout: &u32,
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        notification: &ExtIdleNotificationV1,
        timeout: &u32,
    ) {
        state.inner.seen.push(Seen::IdleDestroyed(*timeout));
        state
            .inner
            .notifications
            .retain(|(_, held)| held != notification);
    }
}

/// Every protocol a test uses, and the two outputs.
fn everything() -> Vec<Proto> {
    vec![
        Proto::Output(A),
        Proto::Output(B),
        Proto::Seat,
        Proto::Outputs,
        Proto::ExtToplevels,
        Proto::WlrToplevels,
        Proto::Workspaces,
        Proto::Idle,
    ]
}

fn compositor(dir: &Path, name: &str, protos: &[Proto]) -> Fake {
    let inner = Compositor {
        finish_on_stop: true,
        ..Compositor::default()
    };
    fake::Fake::start(dir, name, inner, |state, handle| {
        for proto in protos {
            state.advertise(handle, *proto);
        }
    })
}

/// The compositor with `protos`, and the service connected to it, wanting nothing yet.
async fn rig(protos: &[Proto]) -> (TempDir, Fake, Started) {
    let dir = TempDir::new().unwrap();
    let fake = compositor(dir.path(), "fake-protocols-0", protos);
    let running = fake::start(&fake.socket).await;
    (dir, fake, running)
}

impl Fake {
    async fn bound(&self, proto: Proto) {
        self.until(move |state| state.bound(proto), |bound| *bound)
            .await;
    }

    async fn unbound(&self, proto: Proto) {
        self.until(move |state| state.bound(proto), |bound| !*bound)
            .await;
    }

    fn seen(&self) -> Vec<Seen> {
        self.call(|state, _| state.inner.seen.clone())
    }

    async fn seen_until(&self, check: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        self.until(|state| state.inner.seen.clone(), |seen| check(seen))
            .await
    }

    async fn saw(&self, request: &'static str) {
        self.seen_until(|seen| seen.contains(&Seen::Request(request)))
            .await;
    }

    fn answers(&self, answers: &[Answer]) {
        let answers = answers.to_vec();
        self.call(move |state, _| state.inner.answers.extend(answers));
    }
}

/// Long enough for what the compositor sent to have been handled, where nothing observable
/// follows from it.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(250)).await;
}

fn id(name: &str) -> OutputId {
    OutputId(name.into())
}

fn stage_scale(running: &Started, name: &str) {
    running.commands.send(Command::SetOutput {
        id: id(name),
        change: OutputChange::Scale(2.0),
    });
}

fn apply(running: &Started, confirm_within: Duration) {
    running
        .commands
        .send(Command::ApplyOutputs { confirm_within });
}

fn configuration(apply: bool, serial: u32, enabled: usize, disabled: usize) -> Seen {
    Seen::Configuration {
        apply,
        serial,
        enabled,
        disabled,
    }
}

// outputs

#[tokio::test]
async fn heads_and_modes_are_published_at_done_and_go_when_they_finish() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantOutputs(true));
            fake.bound(Proto::Outputs).await;

            let (_head_a, modes_a) = fake.call(|state, handle| {
                let made = state.head(handle, A, &[(1920, 1080, 60_000), (1280, 720, 60_000)]);
                state.output_done();
                made
            });
            let state = until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;
            let [head] = state.heads.as_slice() else {
                panic!("one head: {state:?}");
            };
            assert_eq!(head.id, id(A));
            assert!(head.enabled);
            assert_eq!(head.modes.len(), 2);
            assert!(head.modes[0].preferred && !head.modes[1].preferred);
            assert_eq!(head.current_mode, Some(ModeId("1920x1080@60000".into())));
            assert_eq!((head.width, head.height), (1920, 1080));

            // a head without modes is listed too, and the order is the announcement's
            let (head_b, _) = fake.call(|state, handle| {
                let made = state.head(handle, B, &[]);
                state.output_done();
                made
            });
            let state = until(&mut running.states.outputs, |state| state.heads.len() == 2).await;
            assert_eq!(state.heads[1].id, id(B));
            assert_eq!(state.heads[1].current_mode, None);

            // a mode and a head that finish: the next `done` shows the list without them
            fake.call(move |state, _| {
                modes_a[1].finished();
                head_b.finished();
                state.output_done();
            });
            let state = until(&mut running.states.outputs, |state| state.heads.len() == 1).await;
            assert_eq!(state.heads[0].modes.len(), 1);
            assert_eq!(state.heads[0].id, id(A));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn nothing_is_published_before_the_first_done_and_a_head_closed_before_it_never_shows() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantOutputs(true));
            fake.bound(Proto::Outputs).await;

            fake.call(|state, handle| {
                state.head(handle, A, &[(800, 600, 60_000)]);
            });
            settle().await;
            assert_eq!(running.states.outputs.get().heads, []);

            // a head that finishes before it was ever complete is not a head
            fake.call(|state, handle| {
                let (head, modes) = state.head(handle, B, &[(640, 480, 60_000)]);
                modes[0].finished();
                head.finished();
                state.output_done();
            });
            let state = until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;
            let ids: Vec<_> = state.heads.iter().map(|head| head.id.clone()).collect();
            assert_eq!(ids, [id(A)]);
            assert_eq!(state.heads[0].modes.len(), 1);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn an_applied_configuration_is_tested_first_and_then_applied_under_the_serial_of_the_last_done()
 {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantOutputs(true));
            fake.bound(Proto::Outputs).await;
            let serial = fake.call(|state, handle| {
                state.head(handle, A, &[(1920, 1080, 60_000)]);
                state.head(handle, B, &[(1024, 768, 60_000)]);
                state.output_done()
            });
            until(&mut running.states.outputs, |state| state.heads.len() == 2).await;

            fake.answers(&[Answer::Succeed, Answer::Succeed]);
            stage_scale(&running, A);
            apply(&running, Duration::ZERO);
            assert_eq!(
                running.ended::<outputs::Apply>("Outputs").await,
                AttemptValue::DONE
            );
            let state = until(&mut running.states.outputs, |state| !state.staged).await;
            assert_eq!(state.status, OutputStatus::Idle);
            // a complete configuration: every head present, enabled
            assert_eq!(
                fake.seen(),
                [
                    configuration(false, serial, 2, 0),
                    configuration(true, serial, 2, 0)
                ]
            );
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_configuration_the_compositor_fails_or_cancels_ends_as_refused_or_outdated() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantOutputs(true));
            fake.bound(Proto::Outputs).await;
            fake.call(|state, handle| {
                state.head(handle, A, &[(1920, 1080, 60_000)]);
                state.output_done();
            });
            until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;

            fake.answers(&[Answer::Fail]);
            stage_scale(&running, A);
            apply(&running, Duration::ZERO);
            let failed = running.ended::<outputs::Apply>("Outputs").await;
            assert_eq!(
                failed
                    .failure::<OutputFailureReason>()
                    .map(|failure| failure.reason),
                Some(OutputFailureReason::Refused)
            );
            // refused changes stay staged, and only the test went out
            assert!(running.states.outputs.get().staged);
            assert_eq!(fake.seen().len(), 1);

            fake.answers(&[Answer::Cancel]);
            apply(&running, Duration::ZERO);
            let failed = running.ended::<outputs::Apply>("Outputs").await;
            assert_eq!(
                failed
                    .failure::<OutputFailureReason>()
                    .map(|failure| failure.reason),
                Some(OutputFailureReason::Outdated)
            );
            assert!(running.states.outputs.get().staged);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_head_removed_while_a_configuration_is_out_is_left_out_of_the_next_step() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantOutputs(true));
            fake.bound(Proto::Outputs).await;
            let (head_b, first) = fake.call(|state, handle| {
                state.head(handle, A, &[(1920, 1080, 60_000)]);
                let (head_b, _) = state.head(handle, B, &[(1024, 768, 60_000)]);
                (head_b, state.output_done())
            });
            until(&mut running.states.outputs, |state| state.heads.len() == 2).await;

            // no answers: the test of the apply waits at the compositor
            stage_scale(&running, A);
            apply(&running, Duration::ZERO);
            fake.until(|state| state.inner.held.len(), |held| *held == 1)
                .await;

            let second = fake.call(move |state, _| {
                head_b.finished();
                state.output_done()
            });
            assert_ne!(first, second);
            until(&mut running.states.outputs, |state| state.heads.len() == 1).await;

            // the test passes; the apply that follows is made on what is left, under the new serial
            fake.call(|state, _| state.answer_held(Answer::Succeed));
            fake.until(|state| state.inner.held.len(), |held| *held == 1)
                .await;
            assert_eq!(
                fake.seen(),
                [
                    configuration(false, first, 2, 0),
                    configuration(true, second, 1, 0)
                ]
            );

            // and the apply is cancelled: the outputs changed once more
            fake.call(|state, _| state.answer_held(Answer::Cancel));
            let failed = running.ended::<outputs::Apply>("Outputs").await;
            assert_eq!(
                failed
                    .failure::<OutputFailureReason>()
                    .map(|failure| failure.reason),
                Some(OutputFailureReason::Outdated)
            );
            assert_eq!(running.states.outputs.get().heads.len(), 1);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_rollback_cancelled_because_the_serial_changed_waits_for_the_next_done() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantOutputs(true));
            fake.bound(Proto::Outputs).await;
            let first = fake.call(|state, handle| {
                state.head(handle, A, &[(1920, 1080, 60_000)]);
                state.output_done()
            });
            until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;

            fake.answers(&[Answer::Succeed, Answer::Succeed]);
            stage_scale(&running, A);
            apply(&running, Duration::from_secs(300));
            until(&mut running.states.outputs, |state| {
                state.status == OutputStatus::Confirming
            })
            .await;

            // taking the change back: the compositor's outputs changed under the way back
            running.commands.send(Command::RevertOutputs);
            fake.until(|state| state.inner.held.len(), |held| *held == 1)
                .await;
            fake.call(|state, _| state.answer_held(Answer::Cancel));
            settle().await;
            assert_eq!(fake.seen().len(), 3, "the restore waits: {:?}", fake.seen());

            // the next `done` carries the new serial, and the restore goes out under it
            let second = fake.call(|state, _| state.output_done());
            let seen = fake.seen_until(|seen| seen.len() == 4).await;
            assert_eq!(seen[3], configuration(true, second, 1, 0));
            assert_ne!(first, second);
            fake.call(|state, _| state.answer_held(Answer::Succeed));
            until(&mut running.states.outputs, |state| {
                state.status == OutputStatus::Reverted
            })
            .await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_change_while_one_waits_for_its_confirmation_is_not_allowed() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantOutputs(true));
            fake.bound(Proto::Outputs).await;
            fake.call(|state, handle| {
                state.head(handle, A, &[(1920, 1080, 60_000)]);
                state.output_done()
            });
            until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;
            fake.answers(&[Answer::Succeed, Answer::Succeed]);
            stage_scale(&running, A);
            apply(&running, Duration::from_secs(300));
            assert_eq!(
                running.ended::<outputs::Apply>("Outputs").await,
                AttemptValue::DONE
            );
            let state = until(&mut running.states.outputs, |state| {
                state.status == OutputStatus::Confirming
            })
            .await;
            let wall = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            assert!(
                state.confirm_end > wall + 295.0 && state.confirm_end <= wall + 300.0,
                "{} at {wall}",
                state.confirm_end
            );

            // until it is confirmed or taken back, no other change goes out
            apply(&running, Duration::ZERO);
            let failed = running.ended::<outputs::Apply>("Outputs").await;
            assert_eq!(
                failed
                    .failure::<OutputFailureReason>()
                    .map(|failure| failure.reason),
                Some(OutputFailureReason::NotAllowed)
            );
            running.commands.send(Command::TestOutputs);
            let failed = running.ended::<outputs::Test>("Outputs").await;
            assert_eq!(
                failed
                    .failure::<OutputFailureReason>()
                    .map(|failure| failure.reason),
                Some(OutputFailureReason::NotAllowed)
            );
            assert_eq!(fake.seen().len(), 2, "nothing went out: {:?}", fake.seen());
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn an_output_change_binds_the_protocol_and_waits_for_the_outputs_it_needs() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = rig(&everything()).await;
            // nothing reads the outputs: the change binds them itself, and the apply that follows
            // at once waits for the compositor to announce them
            fake.answers(&[Answer::Succeed, Answer::Succeed]);
            stage_scale(&running, A);
            apply(&running, Duration::ZERO);
            fake.bound(Proto::Outputs).await;
            let serial = fake.call(|state, handle| {
                state.head(handle, A, &[(1920, 1080, 60_000)]);
                state.output_done()
            });
            assert_eq!(
                running.ended::<outputs::Apply>("Outputs").await,
                AttemptValue::DONE
            );
            // applied and nobody reads: the protocol goes again
            fake.unbound(Proto::Outputs).await;
            assert_eq!(
                fake.seen(),
                [
                    configuration(false, serial, 1, 0),
                    configuration(true, serial, 1, 0),
                    Seen::Request("outputs.stop")
                ]
            );
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_capture_the_compositor_cant_take_fails_not_supported_and_a_save_or_copy_without_a_still_fails_not_ready()
 {
    LocalSet::new()
        .run_until(async {
            let (dir, _fake, running) = rig(&everything()).await;
            running.commands.send(Command::CaptureStill(
                atria_protocols::CaptureTarget::Output(id(A)),
            ));
            let failed = running.ended::<capture::Capture>("Capture").await;
            assert_eq!(
                failed
                    .failure::<CaptureFailureReason>()
                    .map(|failure| failure.reason),
                Some(CaptureFailureReason::NotSupported),
                "{failed:?}"
            );
            assert!(
                running
                    .snapshot
                    .borrow()
                    .answer_of(&fake::still_ask())
                    .is_none()
            );

            // a save and a copy of the whole or of a region are one attempt each
            let path = dir.path().join("shot.png");
            for region in [
                None,
                Some(Region {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                }),
            ] {
                running.commands.send(Command::SaveStill {
                    path: path.clone(),
                    region,
                });
                let failed = running.ended::<capture::Save>("Capture").await;
                assert_eq!(
                    failed
                        .failure::<CaptureFailureReason>()
                        .map(|failure| failure.reason),
                    Some(CaptureFailureReason::NotReady),
                    "{region:?}"
                );
                running.commands.send(Command::CopyStill { region });
                let failed = running.ended::<capture::Copy>("Capture").await;
                assert_eq!(
                    failed
                        .failure::<CaptureFailureReason>()
                        .map(|failure| failure.reason),
                    Some(CaptureFailureReason::NotReady),
                    "{region:?}"
                );
            }
            assert!(!path.exists());
            running.shutdown().await;
        })
        .await;
}

// windows

#[tokio::test]
async fn a_window_both_protocols_announce_is_one_window_with_the_state_of_the_manager() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;
            fake.bound(Proto::Output(A)).await;

            fake.call(|state, handle| {
                state.window(handle, "id-1", "foot", "shell", &[ACTIVATED]);
            });
            let state = until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.controllable)
            })
            .await;
            let [window] = state.toplevels.as_slice() else {
                panic!("one window: {state:?}");
            };
            assert_eq!(window.id.0, "id-1");
            assert_eq!(
                (window.app_id.as_str(), window.title.as_str()),
                ("foot", "shell")
            );
            assert_eq!(window.output.as_deref(), Some(A));
            assert!(
                window.activated && !window.fullscreen && !window.maximized && !window.minimized
            );
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn the_ids_are_identifiers_only_where_the_list_exists() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.call(|state, handle| {
                state.window(handle, "id-1", "foot", "shell", &[]);
            });
            let state = until(&mut running.states.toplevels, |state| {
                !state.toplevels.is_empty()
            })
            .await;
            assert!(state.identified);
            assert_eq!(state.toplevels[0].id.0, "id-1");
            running.shutdown().await;

            // only `wlr` announces the window: its id is made up, and no capture takes it
            let (_dir, fake, mut running) =
                rig(&[Proto::Seat, Proto::Output(A), Proto::WlrToplevels]).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::WlrToplevels).await;
            fake.call(|state, handle| {
                state.wlr_window(handle, "foot", "shell", words(&[]), Some(A), true);
            });
            let state = until(&mut running.states.toplevels, |state| {
                !state.toplevels.is_empty()
            })
            .await;
            assert!(!state.identified);
            assert!(state.toplevels[0].id.0.starts_with("wlr-"));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn an_event_counts_under_the_name_of_its_protocol() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.call(|state, handle| {
                state.window(handle, "id-1", "foot", "shell", &[ACTIVATED]);
            });
            until(&mut running.states.toplevels, |state| {
                !state.toplevels.is_empty()
            })
            .await;
            // the rows of every service running in this binary add up here, so only lower
            // bounds hold while other tests run beside this one
            let runs = |name: &str| {
                atria_core::service_metrics()
                    .iter()
                    .flat_map(|row| &row.parts)
                    .filter(|part| part.name == name)
                    .map(|part| part.runs)
                    .sum::<u64>()
            };
            assert!(runs("toplevels") >= 2, "a handle and its title");
            assert!(runs("outputs") >= 1, "the outputs it bound");
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn state_flags_of_values_nobody_knows_are_ignored_and_the_next_array_replaces_the_flags() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::WlrToplevels).await;
            fake.bound(Proto::ExtToplevels).await;

            // maximized, a value from the future, fullscreen, and three bytes that are no value at all
            let mut raw = words(&[MAXIMIZED, 99, FULLSCREEN]);
            raw.extend([1, 2, 3]);
            let (_ext, wlr) = fake.call(move |state, handle| {
                let ext = state.ext_window(handle, "id-1", "app", "title", true);
                let wlr = state.wlr_window(handle, "app", "title", raw, None, true);
                (ext, wlr)
            });
            let state = until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.controllable)
            })
            .await;
            let window = &state.toplevels[0];
            assert!(window.maximized && window.fullscreen);
            assert!(!window.activated && !window.minimized);

            fake.call(move |_, _| {
                wlr.state(words(&[MINIMIZED, ACTIVATED]));
                wlr.done();
            });
            let state = until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.activated)
            })
            .await;
            let window = &state.toplevels[0];
            assert!(window.minimized && !window.maximized && !window.fullscreen);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_handle_closed_before_its_first_done_never_shows_and_is_destroyed() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;

            fake.call(|state, handle| {
                let ext = state.ext_window(handle, "gone", "a", "t", false);
                ext.closed();
                let wlr = state.wlr_window(handle, "a", "t", Vec::new(), None, false);
                wlr.closed();
                state.window(handle, "id-2", "b", "u", &[]);
            });
            let state = until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.controllable)
            })
            .await;
            let ids: Vec<_> = state
                .toplevels
                .iter()
                .map(|window| window.id.0.as_str())
                .collect();
            assert_eq!(ids, ["id-2"]);
            fake.saw("ext_handle.destroy").await;
            fake.saw("wlr_handle.destroy").await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_closed_window_leaves_the_list_and_the_one_activated_last_comes_first() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;

            let handles = fake.call(|state, handle| {
                let one = state.window(handle, "id-1", "one", "1", &[]);
                let two = state.window(handle, "id-2", "two", "2", &[]);
                let three = state.window(handle, "id-3", "three", "3", &[]);
                [one, two, three]
            });
            let ids = |state: &atria_protocols::ToplevelsState| -> Vec<String> {
                state
                    .toplevels
                    .iter()
                    .map(|window| window.id.0.clone())
                    .collect()
            };
            let state = until(&mut running.states.toplevels, |state| {
                state.toplevels.len() == 3
                    && state.toplevels.iter().all(|window| window.controllable)
            })
            .await;
            assert_eq!(ids(&state), ["id-1", "id-2", "id-3"]);

            let [one, two, three] = handles;
            fake.call(move |_, _| {
                three.1.state(words(&[ACTIVATED]));
                three.1.done();
                // closed on both protocols
                two.0.closed();
                two.1.closed();
                drop(one);
            });
            let state = until(&mut running.states.toplevels, |state| {
                state.toplevels.len() == 2
            })
            .await;
            assert_eq!(ids(&state), ["id-3", "id-1"]);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_manager_that_finishes_leaves_its_windows_and_a_new_want_binds_it_again() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;
            let (ext, _wlr) =
                fake.call(|state, handle| state.window(handle, "id-1", "app", "old", &[]));
            until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.controllable)
            })
            .await;

            // both managers finish on their own, and their handles go on being heard
            fake.call(move |state, _| {
                latest(&state.inner.ext_lists).finished();
                latest(&state.inner.wlr_managers).finished();
                ext.title("new".into());
                ext.done();
            });
            let state = until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.title == "new")
            })
            .await;
            assert_eq!(state.supported, Some(true));
            assert_eq!(state.toplevels.len(), 1);

            // nothing wants them any more: the list goes, and the answer to "supported" stays
            running.commands.send(Command::WantToplevels(false));
            let state = until(&mut running.states.toplevels, |state| {
                state.toplevels.is_empty()
            })
            .await;
            assert_eq!(state.supported, Some(true));
            fake.unbound(Proto::ExtToplevels).await;

            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;
            fake.call(|state, handle| state.window(handle, "id-2", "app", "again", &[]));
            let state = until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.controllable)
            })
            .await;
            assert_eq!(state.toplevels[0].id.0, "id-2");
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_window_whose_parent_closes_stays_and_windows_announced_after_the_want_ended_are_let_go()
{
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            // the outputs' want keeps the connection while the windows go
            running.commands.send(Command::WantOutputs(true));
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;

            let (parent, child_ext, child_wlr) = fake.call(|state, handle| {
                let parent = state.window(handle, "parent", "app", "parent", &[]);
                let child_ext = state.ext_window(handle, "child", "app", "child", true);
                let manager = latest(&state.inner.wlr_managers);
                let child_wlr: ZwlrForeignToplevelHandleV1 =
                    child::<_, _, State>(handle, &manager, ());
                manager.toplevel(&child_wlr);
                child_wlr.title("child".into());
                child_wlr.app_id("app".into());
                child_wlr.parent(Some(&parent.1));
                child_wlr.done();
                (parent, child_ext, child_wlr)
            });
            until(&mut running.states.toplevels, |state| {
                state.toplevels.len() == 2
                    && state.toplevels.iter().all(|window| window.controllable)
            })
            .await;

            fake.call(move |_, _| {
                parent.0.closed();
                parent.1.closed();
            });
            let state = until(&mut running.states.toplevels, |state| {
                state.toplevels.len() == 1
            })
            .await;
            assert_eq!(state.toplevels[0].id.0, "child");

            // the want ends but the connection stays; the managers go on announcing until they are
            // told to stop, and nothing they announce is kept
            fake.call(|state, _| state.inner.finish_on_stop = false);
            running.commands.send(Command::WantToplevels(false));
            until(&mut running.states.toplevels, |state| {
                state.toplevels.is_empty()
            })
            .await;
            fake.saw("ext_list.stop").await;
            fake.call(move |state, handle| {
                drop((child_ext, child_wlr));
                state.ext_window(handle, "late", "app", "late", true);
                state.wlr_window(handle, "app", "late", Vec::new(), None, true);
            });
            fake.until(
                |state| {
                    state
                        .inner
                        .seen
                        .iter()
                        .filter(|seen| **seen == Seen::Request("ext_handle.destroy"))
                        .count()
                },
                // the parent's, the child's at the stop, and the late one
                |count| *count >= 3,
            )
            .await;
            settle().await;
            assert_eq!(running.states.toplevels.get().toplevels, []);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn activate_and_close_reach_the_manager_handle_of_the_window() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantToplevels(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;
            fake.bound(Proto::Seat).await;
            fake.call(|state, handle| state.window(handle, "id-1", "app", "t", &[]));
            until(&mut running.states.toplevels, |state| {
                state
                    .toplevels
                    .first()
                    .is_some_and(|window| window.controllable)
            })
            .await;

            running
                .commands
                .send(Command::Activate(atria_protocols::ToplevelId(
                    "id-1".into(),
                )));
            running
                .commands
                .send(Command::Close(atria_protocols::ToplevelId("id-1".into())));
            // an id nobody knows is dropped
            running
                .commands
                .send(Command::Close(atria_protocols::ToplevelId("nobody".into())));
            fake.saw("wlr_handle.activate").await;
            fake.saw("wlr_handle.close").await;
            settle().await;
            let closes = fake
                .seen()
                .iter()
                .filter(|seen| **seen == Seen::Request("wlr_handle.close"))
                .count();
            assert_eq!(closes, 1);
            running.shutdown().await;
        })
        .await;
}

// workspaces

#[tokio::test]
async fn workspaces_are_published_at_done_with_the_output_of_their_group() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantWorkspaces(true));
            fake.bound(Proto::Workspaces).await;
            fake.bound(Proto::Output(A)).await;
            fake.bound(Proto::Output(B)).await;

            fake.call(|state, handle| {
                let group = state.group(handle, Some(A));
                state.workspace(handle, Some("w1"), "one", WORKSPACE_ACTIVE, Some(&group));
                state.workspace(handle, Some("w2"), "two", 0, None);
            });
            // half a batch is not shown
            settle().await;
            assert_eq!(running.states.workspaces.get().workspaces, []);

            fake.call(|state, _| state.workspaces_done());
            let state = until(&mut running.states.workspaces, |state| {
                !state.workspaces.is_empty()
            })
            .await;
            let [one, two] = state.workspaces.as_slice() else {
                panic!("two workspaces: {state:?}");
            };
            assert_eq!(one.id, WorkspaceId("w1".into()));
            assert_eq!(one.output.as_deref(), Some(A));
            assert!(one.active);
            assert_eq!(two.output, None);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_workspace_that_moves_to_another_group_follows_its_output_and_a_group_without_outputs_has_none()
 {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantWorkspaces(true));
            fake.bound(Proto::Workspaces).await;
            fake.bound(Proto::Output(A)).await;
            fake.bound(Proto::Output(B)).await;

            let (first, second, workspace) = fake.call(|state, handle| {
                let first = state.group(handle, Some(A));
                let second = state.group(handle, Some(B));
                let workspace = state.workspace(handle, Some("w1"), "one", 0, Some(&first));
                state.workspaces_done();
                (first, second, workspace)
            });
            let state = until(&mut running.states.workspaces, |state| {
                !state.workspaces.is_empty()
            })
            .await;
            assert_eq!(state.workspaces[0].output.as_deref(), Some(A));

            {
                let (workspace, second) = (workspace.clone(), second.clone());
                fake.call(move |state, _| {
                    first.workspace_leave(&workspace);
                    second.workspace_enter(&workspace);
                    state.workspaces_done();
                });
            }
            let state = until(&mut running.states.workspaces, |state| {
                state
                    .workspaces
                    .first()
                    .is_some_and(|row| row.output.as_deref() == Some(B))
            })
            .await;
            assert_eq!(state.workspaces.len(), 1);

            // its group's output goes
            fake.call(move |state, _| {
                let output = state.output_of(B, &second).expect("a bound output");
                second.output_leave(&output);
                state.workspaces_done();
            });
            until(&mut running.states.workspaces, |state| {
                state
                    .workspaces
                    .first()
                    .is_some_and(|row| row.output.is_none())
            })
            .await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn workspace_states_with_unknown_bits_removals_and_a_missing_id_are_handled() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantWorkspaces(true));
            fake.bound(Proto::Workspaces).await;
            fake.bound(Proto::Output(A)).await;

            let (group, one, two) = fake.call(|state, handle| {
                let group = state.group(handle, Some(A));
                let bits = WORKSPACE_URGENT | WORKSPACE_HIDDEN | WORKSPACE_UNKNOWN;
                let one = state.workspace(handle, Some("w1"), "one", bits, Some(&group));
                // no id: a made-up one stands in for it
                let two = state.workspace(handle, None, "web", WORKSPACE_ACTIVE, Some(&group));
                state.workspaces_done();
                (group, one, two)
            });
            let state = until(&mut running.states.workspaces, |state| {
                state.workspaces.len() == 2
            })
            .await;
            assert!(
                !state.workspaces[0].active
                    && state.workspaces[0].urgent
                    && state.workspaces[0].hidden
            );
            let made_up = state.workspaces[1].id.clone();
            assert_ne!(made_up, WorkspaceId("web".into()), "names are not unique");
            assert!(state.workspaces[1].active);

            // a state change is a batch like any other
            {
                let two = two.clone();
                fake.call(move |state, _| {
                    two.state(ext_workspace_handle_v1::State::empty());
                    one.removed();
                    state.workspaces_done();
                });
            }
            let state = until(&mut running.states.workspaces, |state| {
                state.workspaces.len() == 1
            })
            .await;
            assert_eq!(state.workspaces[0].id, made_up);
            assert!(!state.workspaces[0].active);
            fake.saw("workspace.destroy").await;

            // a group that goes takes its workspaces' output with it
            fake.call(move |state, _| {
                group.removed();
                state.workspaces_done();
            });
            fake.saw("group.destroy").await;
            let state = until(&mut running.states.workspaces, |state| {
                state
                    .workspaces
                    .first()
                    .is_some_and(|row| row.output.is_none())
            })
            .await;
            assert_eq!(state.workspaces.len(), 1);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn activating_a_workspace_sends_the_request_and_a_commit() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantWorkspaces(true));
            fake.bound(Proto::Workspaces).await;
            fake.call(|state, handle| {
                let group = state.group(handle, None);
                state.workspace(handle, Some("w1"), "one", 0, Some(&group));
                state.workspaces_done();
            });
            until(&mut running.states.workspaces, |state| {
                !state.workspaces.is_empty()
            })
            .await;

            running
                .commands
                .send(Command::ActivateWorkspace(WorkspaceId("w1".into())));
            let seen = fake
                .seen_until(|seen| seen.contains(&Seen::Request("workspace.commit")))
                .await;
            assert_eq!(
                seen,
                [
                    Seen::Request("workspace.activate"),
                    Seen::Request("workspace.commit")
                ]
            );
            running.shutdown().await;
        })
        .await;
}

// Compositor

#[tokio::test]
async fn compositor_has_the_windows_of_both_protocols_and_the_actions_reach_them() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantCompositorWindows(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;
            fake.bound(Proto::Seat).await;

            fake.call(|state, handle| {
                state.window(handle, "id-1", "foot", "shell", &[ACTIVATED, FULLSCREEN]);
                // a window only the list announces has the identifier and no state
                state.ext_window(handle, "id-2", "mpv", "film", true);
            });
            let state = until(&mut running.states.compositor, |state| {
                state.windows.len() == 2
                    && state
                        .windows
                        .iter()
                        .any(|window| window.focused && window.fullscreen)
            })
            .await;
            let shell = &state.windows[0];
            assert_eq!(shell.id.0, "id-1");
            assert_eq!(
                (
                    shell.app_id.as_str(),
                    shell.title.as_str(),
                    shell.output.as_str()
                ),
                ("foot", "shell", A)
            );
            assert!(shell.focused && shell.fullscreen && !shell.minimized);
            assert_eq!(shell.workspace.0, "");
            assert_eq!(state.windows[1].id.0, "id-2");

            running
                .commands
                .send(Command::Activate(atria_protocols::ToplevelId(
                    "id-1".into(),
                )));
            running.commands.send(Command::SetMinimized {
                id: atria_protocols::ToplevelId("id-1".into()),
                minimized: true,
            });
            // setters of one window that wait together in the mailbox are one: the last wins; so
            // the first is served before the second goes
            fake.saw("wlr_handle.set_minimized").await;
            running.commands.send(Command::SetMinimized {
                id: atria_protocols::ToplevelId("id-1".into()),
                minimized: false,
            });
            running.commands.send(Command::CompositorSetFullscreen {
                id: "id-1".into(),
                fullscreen: false,
            });
            running
                .commands
                .send(Command::Close(atria_protocols::ToplevelId("id-1".into())));
            // no protocol moves a window, and an id nobody knows is dropped
            running.commands.send(Command::CompositorMoveToWorkspace {
                window: "id-1".into(),
                workspace: "w1".into(),
            });
            running
                .commands
                .send(Command::Close(atria_protocols::ToplevelId("nobody".into())));
            let seen = fake
                .seen_until(|seen| seen.contains(&Seen::Request("wlr_handle.close")))
                .await;
            settle().await;
            let requests: Vec<_> = fake
                .seen()
                .into_iter()
                .filter(
                    |seen| matches!(seen, Seen::Request(name) if name.starts_with("wlr_handle.")),
                )
                .collect();
            assert_eq!(
                requests,
                [
                    "wlr_handle.activate",
                    "wlr_handle.set_minimized",
                    "wlr_handle.unset_minimized",
                    "wlr_handle.unset_fullscreen",
                    "wlr_handle.close",
                ]
                .map(Seen::Request),
                "{seen:?}"
            );
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn compositor_has_the_visible_workspaces_by_output_and_switching_reaches_the_compositor() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            running.commands.send(Command::WantWorkspaces(true));
            fake.bound(Proto::Workspaces).await;
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::Outputs).await;
            running.until_available().await;

            fake.call(|state, handle| {
                let group = state.group(handle, Some(A));
                let one =
                    state.workspace(handle, Some("w1"), "one", WORKSPACE_ACTIVE, Some(&group));
                one.coordinates(words(&[1]));
                state.workspace(handle, Some("w2"), "two", 0, Some(&group));
                state.workspace(handle, Some("w3"), "hidden", WORKSPACE_HIDDEN, Some(&group));
                state.window(handle, "id-1", "foot", "shell", &[ACTIVATED]);
                state.workspaces_done();
            });
            let state = until(&mut running.states.compositor, |state| {
                state.workspaces.len() == 2
                    && state.workspaces.iter().any(|workspace| workspace.focused)
            })
            .await;
            let [one, two] = state.workspaces.as_slice() else {
                panic!("two workspaces, the hidden one left out: {state:?}");
            };
            assert_eq!((one.id.0.as_str(), one.name.as_str()), ("w1", "one"));
            assert_eq!((one.number, one.output.as_str()), (Some(1), A));
            assert!(one.visible && one.focused && !two.visible && !two.focused);
            assert!(one.windows.is_empty() && one.front.is_none());

            running
                .commands
                .send(Command::ActivateWorkspace(WorkspaceId("w2".into())));
            let seen = fake
                .seen_until(|seen| seen.contains(&Seen::Request("workspace.commit")))
                .await;
            assert_eq!(
                seen,
                [
                    Seen::Request("workspace.activate"),
                    Seen::Request("workspace.commit")
                ]
            );
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_window_action_with_no_reader_binds_the_windows_until_it_reaches_the_window() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = rig(&everything()).await;
            fake.call(|state, _| {
                state.inner.preload = vec![("id-1".into(), "foot".into(), "shell".into())];
            });
            // nothing reads the windows: a key binding's call
            running
                .commands
                .send(Command::Activate(atria_protocols::ToplevelId(
                    "id-1".into(),
                )));
            fake.saw("wlr_handle.activate").await;
            // the windows are let go again
            fake.unbound(Proto::WlrToplevels).await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn actions_in_a_burst_with_no_reader_all_reach_the_window_in_order() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = rig(&everything()).await;

            fake.call(|state, _| {
                state.inner.preload = vec![("id-1".into(), "foot".into(), "shell".into())];
            });
            let id = || atria_protocols::ToplevelId("id-1".into());
            running.commands.send(Command::SetMinimized {
                id: id(),
                minimized: false,
            });
            running.commands.send(Command::Activate(id()));
            fake.saw("wlr_handle.activate").await;
            let requests: Vec<_> = fake
                .seen()
                .into_iter()
                .filter(
                    |seen| matches!(seen, Seen::Request(name) if name.starts_with("wlr_handle.") && *name != "wlr_handle.destroy"),
                )
                .collect();
            assert_eq!(
                requests,
                ["wlr_handle.unset_minimized", "wlr_handle.activate"].map(Seen::Request)
            );
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn an_action_on_a_target_nobody_lists_doesnt_hold_back_the_next() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = rig(&everything()).await;
            fake.call(|state, _| {
                state.inner.preload = vec![("id-2".into(), "foot".into(), "shell".into())];
            });
            let id = |id: &str| atria_protocols::ToplevelId(id.into());
            let began = std::time::Instant::now();
            // a window that closed, then a listed one
            running.commands.send(Command::Close(id("nobody")));
            running.commands.send(Command::Activate(id("id-2")));
            fake.saw("wlr_handle.activate").await;
            assert!(
                began.elapsed() < Duration::from_millis(500),
                "the unknown target is dropped once the windows are in, not after the wait"
            );
            assert!(!fake.seen().contains(&Seen::Request("wlr_handle.close")));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_workspace_action_with_no_reader_binds_the_workspaces_until_it_reaches_the_workspace() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = rig(&everything()).await;
            running
                .commands
                .send(Command::ActivateWorkspace(WorkspaceId("w1".into())));
            fake.bound(Proto::Workspaces).await;
            fake.call(|state, handle| {
                let group = state.group(handle, None);
                state.workspace(handle, Some("w1"), "one", 0, Some(&group));
                state.workspaces_done();
            });
            fake.saw("workspace.activate").await;
            fake.unbound(Proto::Workspaces).await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn an_action_for_a_window_nobody_lists_is_given_up_on() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, running) = rig(&everything()).await;
            running
                .commands
                .send(Command::Close(atria_protocols::ToplevelId("nobody".into())));
            // the windows are let go as soon as they are in, and nothing was sent
            fake.saw("wlr_manager.stop").await;
            assert!(!fake.seen().contains(&Seen::Request("wlr_handle.close")));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn windows_not_read_publish_nothing_for_a_title_and_only_the_focused_output_counts() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&everything()).await;
            // only the workspaces are read: the windows are bound for the focused output alone
            running.commands.send(Command::WantWorkspaces(true));
            fake.bound(Proto::ExtToplevels).await;
            fake.bound(Proto::WlrToplevels).await;
            fake.bound(Proto::Workspaces).await;
            let (ext, wlr) = fake.call(|state, handle| {
                let group = state.group(handle, Some(A));
                state.workspace(handle, Some("w1"), "one", WORKSPACE_ACTIVE, Some(&group));
                let group = state.group(handle, Some(B));
                state.workspace(handle, Some("w2"), "two", WORKSPACE_ACTIVE, Some(&group));
                state.workspaces_done();
                state.window(handle, "id-1", "foot", "shell", &[ACTIVATED])
            });
            until(&mut running.states.compositor, |state| {
                state.workspaces.iter().any(|workspace| workspace.focused)
            })
            .await;
            settle().await;
            running.snapshot.borrow_and_update();
            // no row of the list is published for a window nobody reads
            assert_eq!(running.states.toplevels.get().toplevels, []);

            // titles change, and nothing is published
            for title in ["a", "b", "c"] {
                let (ext, wlr) = (ext.clone(), wlr.clone());
                fake.call(move |_, _| {
                    ext.title(title.into());
                    ext.done();
                    wlr.title(title.into());
                    wlr.done();
                });
            }
            settle().await;
            assert!(
                !running.snapshot.has_changed().expect("running"),
                "a title is no news to the workspaces"
            );

            // the window moves to the other output: the focused workspace changes
            fake.call(move |state, _| {
                let from = state.output_of(A, &wlr).expect("an output");
                let to = state.output_of(B, &wlr).expect("an output");
                wlr.output_leave(&from);
                wlr.output_enter(&to);
                wlr.done();
            });
            let state = until(&mut running.states.compositor, |state| {
                state
                    .workspaces
                    .iter()
                    .any(|workspace| workspace.focused && workspace.output == B)
            })
            .await;
            assert_eq!(
                state
                    .workspaces
                    .iter()
                    .filter(|workspace| workspace.focused)
                    .count(),
                1
            );
            running.shutdown().await;
        })
        .await;
}

// availability

#[tokio::test]
async fn a_protocol_advertised_later_is_supported_and_one_withdrawn_is_not() {
    LocalSet::new()
        .run_until(async {
            let (_dir, fake, mut running) = rig(&[Proto::Seat, Proto::Output(A)]).await;
            let state = running.states.workspaces.get();
            assert_eq!(state.supported, Some(false));
            assert_eq!(running.states.toplevels.get().supported, Some(false));

            // the registry is followed while the service runs, with nothing bound for it
            fake.call(|state, handle| {
                state.advertise(handle, Proto::Workspaces);
                state.advertise(handle, Proto::Idle);
            });
            until(&mut running.states.workspaces, |state| {
                state.supported == Some(true)
            })
            .await;
            assert!(!fake.call(|state, _| state.bound(Proto::Workspaces)));
            assert!(!fake.call(|state, _| state.bound(Proto::Idle)));

            running.commands.send(Command::WantWorkspaces(true));
            fake.bound(Proto::Workspaces).await;
            fake.call(|state, handle| {
                let group = state.group(handle, Some(A));
                state.workspace(handle, Some("w1"), "one", 0, Some(&group));
                state.workspaces_done();
            });
            until(&mut running.states.workspaces, |state| {
                state.workspaces.len() == 1
            })
            .await;

            // withdrawn while bound
            fake.call(|state, handle| state.withdraw(handle, Proto::Workspaces));
            let state = until(&mut running.states.workspaces, |state| {
                state.supported == Some(false)
            })
            .await;
            assert!(state.workspaces.len() <= 1);
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_compositor_that_is_not_up_at_the_start_is_waited_for() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let socket = dir.path().join("fake-late-0");
            let mut running = atria_test_support::Running::<atria_protocols::Protocols>::start(
                atria_protocols::ProtocolsConfig::new(
                    socket.clone(),
                    atria_protocols::InputMethodPolicy::Off,
                ),
            );
            let availability = running.until_unavailable().await;
            assert!(!matches!(availability, atria_core::Availability::Available));
            settle().await;
            assert!(!matches!(
                *running.availability.borrow(),
                atria_core::Availability::Available
            ));

            let fake = compositor(dir.path(), "fake-late-0", &everything());
            running.until_available().await;
            let state = Arc::clone(&running.snapshot.borrow().value);
            assert_eq!(state.toplevels.supported, Some(true));
            assert_eq!(state.outputs.supported, Some(true));
            running.shutdown().await;
            drop(fake);
        })
        .await;
}
