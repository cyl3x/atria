//! The PipeWire thread: pipewire-rs's loop, the registry, and the objects bound to it, which can't
//! leave this thread. Its listeners only record into the [`Model`]; after each turn of the loop,
//! [`settle`] binds and drops objects, writes, syncs, and reports, outside any callback.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::thread;

use pipewire::channel;
use pipewire::context::ContextRc;
use pipewire::core::CoreRc;
use pipewire::device::{Device as DeviceProxy, DeviceChangeMask, DeviceListener};
use pipewire::loop_::Timeout;
use pipewire::main_loop::MainLoopRc;
use pipewire::metadata::{Metadata, MetadataListener};
use pipewire::node::{Node, NodeChangeMask, NodeListener};
use pipewire::permissions::PermissionFlags;
use pipewire::properties::{PropertiesBox, properties};
use pipewire::proxy::ProxyT;
use pipewire::registry::{GlobalObject, RegistryRc};
use pipewire::spa::param::ParamType;
use pipewire::spa::pod::Pod;
use pipewire::spa::utils::dict::DictRef;
use pipewire::types::ObjectType;
use tokio::sync::mpsc;
use tracing::{Span, debug, warn};

use crate::Error;
use crate::model::{
    self, Bindings, CardGlobal, Global, Model, NodeGlobal, NodeInfo, ParamFlags, Plan, Request,
    Write,
};
use crate::pod;
use crate::state::AudioState;

/// What the PipeWire thread tells its run.
#[derive(Debug)]
pub(crate) enum Report {
    /// The complete state, sent when it changed. The first one is the first complete state.
    State(Box<AudioState>),
    /// The thread ends with this error; nothing follows.
    Failed(Error),
}

/// The run's side of a PipeWire thread. Dropping it stops the thread.
pub(crate) struct Thread {
    requests: channel::Sender<Request>,
}

impl Thread {
    /// Starts a thread that connects to `socket` and reports to `reports` until it's stopped or
    /// fails. A panic ends it as a failure. It drops `reports` as it ends.
    pub(crate) fn spawn(
        socket: PathBuf,
        reports: mpsc::UnboundedSender<Report>,
    ) -> Result<Self, Error> {
        let (requests, receiver) = channel::channel();
        let span = Span::current();
        thread::Builder::new()
            .name("pipewire".to_owned())
            .spawn(move || {
                let _entered = span.entered();
                let ended =
                    panic::catch_unwind(AssertUnwindSafe(|| follow(&socket, receiver, &reports)))
                        .unwrap_or(Err(Error::ThreadEnded));
                if let Err(error) = ended
                    && reports.send(Report::Failed(error)).is_err()
                {
                    debug!("the run is gone before the thread's failure");
                }
            })
            .map_err(Error::Thread)?;
        Ok(Self { requests })
    }

    /// The side of a thread that records what it's asked, for a test that runs a handler.
    #[cfg(test)]
    pub(crate) fn recording() -> (Self, channel::Receiver<Request>) {
        let (requests, receiver) = channel::channel();
        (Self { requests }, receiver)
    }

    /// Passes `request` on. Never blocks for longer than the thread takes to take its queue.
    pub(crate) fn send(&self, request: Request) {
        if self.requests.send(request).is_err() {
            debug!("the PipeWire thread has ended, a request is dropped");
        }
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        if self.requests.send(Request::Stop).is_err() {
            debug!("the PipeWire thread has ended already");
        }
    }
}

fn setup(what: &'static str) -> impl FnOnce(pipewire::Error) -> Error {
    move |source| Error::Setup {
        what,
        source: Box::new(source),
    }
}

/// Applies an event to the model, from a listener.
fn record(model: &Weak<RefCell<Model>>, apply: impl FnOnce(&mut Model)) {
    let Some(model) = model.upgrade() else {
        return;
    };
    // settle never holds the model across a call into PipeWire, so this fails only if that changes
    if let Ok(mut model) = model.try_borrow_mut() {
        apply(&mut model);
    } else {
        warn!("an event arrived while the model was in use, it's lost");
    }
}

/// Connects and follows PipeWire until a [`Request::Stop`], the run's end, or a failure.
fn follow(
    socket: &Path,
    requests: channel::Receiver<Request>,
    reports: &mpsc::UnboundedSender<Report>,
) -> Result<(), Error> {
    pipewire::init();
    let main_loop = MainLoopRc::new(None).map_err(setup("creating the main loop"))?;
    // no realtime module: it starts a thread of its own and renices this one, for audio processing
    // the service doesn't do
    let context = ContextRc::new(&main_loop, Some(properties! { "module.rt" => "false" }))
        .map_err(setup("creating the context"))?;
    // connected here: given only a path, libpipewire would prefer $PIPEWIRE_REMOTE to it
    let stream = UnixStream::connect(socket).map_err(|source| Error::Connect {
        path: socket.to_owned(),
        source,
    })?;
    let core = context
        .connect_fd_rc(OwnedFd::from(stream), None)
        .map_err(setup("connecting"))?;
    let registry = core
        .get_registry_rc()
        .map_err(setup("getting the registry"))?;
    let model = Rc::new(RefCell::new(Model::default()));

    let _core_listener = core
        .add_listener_local()
        .done({
            let model = Rc::downgrade(&model);
            move |id, seq| {
                if id == model::CORE {
                    record(&model, |model| model.sync_done(seq.seq()));
                }
            }
        })
        .error({
            let model = Rc::downgrade(&model);
            move |object, _seq, code, message| {
                record(&model, |model| model.core_error(object, code, message));
            }
        })
        .register();
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let model = Rc::downgrade(&model);
            move |global| {
                if let Some(global) = read_global(global) {
                    record(&model, |model| model.global_added(global));
                }
            }
        })
        .global_remove({
            let model = Rc::downgrade(&model);
            move |id| record(&model, |model| model.global_removed(id))
        })
        .register();
    let _requests = requests.attach(main_loop.loop_(), {
        let model = Rc::downgrade(&model);
        move |request| record(&model, |model| model.request(request))
    });

    // declared last, so dropped first: proxies go before the registry and core they came from
    let mut proxies = Proxies::default();
    let mut reported = None;
    loop {
        if settle(
            &model,
            &core,
            &registry,
            &mut proxies,
            reports,
            &mut reported,
        )? == Flow::Stop
        {
            return Ok(());
        }
        let dispatched = main_loop.loop_().iterate(Timeout::Infinite);
        if dispatched < 0 {
            let error = io::Error::from_raw_os_error(dispatched.saturating_neg());
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(Error::Loop(error));
            }
        }
    }
}

fn read_global(global: &GlobalObject<&DictRef>) -> Option<Global> {
    let props = global.props;
    let get = |key: &str| props.and_then(|props| props.get(key));
    let id = global.id;
    match global.type_ {
        ObjectType::Node => Some(Global::Node {
            id,
            node: NodeGlobal::read(get),
        }),
        ObjectType::Device => Some(match CardGlobal::read(get) {
            Some(card) => Global::Card { id, card },
            None => Global::Device { id },
        }),
        ObjectType::Metadata => Some(Global::Metadata {
            id,
            name: get("metadata.name").map(str::to_owned),
        }),
        ObjectType::Client => Some(Global::Client {
            id,
            pid: get("pipewire.sec.pid").and_then(|pid| pid.parse().ok()),
        }),
        ObjectType::Link => Some(Global::Link {
            id,
            output: get("link.output.node")?.parse().ok()?,
            input: get("link.input.node")?.parse().ok()?,
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop,
}

/// Acts on what the listeners recorded: ends on a fatal error or a stop, applies the plan's
/// bindings, reads and writes, sends a sync, and reports the state once it's complete and changed.
fn settle(
    model: &Rc<RefCell<Model>>,
    core: &CoreRc,
    registry: &RegistryRc,
    proxies: &mut Proxies,
    reports: &mpsc::UnboundedSender<Report>,
    reported: &mut Option<AudioState>,
) -> Result<Flow, Error> {
    // planned under the borrow, carried out after it: PipeWire may call back into a listener
    let plan = {
        let mut model = model.borrow_mut();
        if let Some(error) = model.take_fatal() {
            return Err(error);
        }
        if model.stopping() {
            return Ok(Flow::Stop);
        }
        model.plan()
    };
    let Plan {
        bindings,
        enumerations,
        profile_enumerations,
        writes,
        sync,
    } = plan;
    proxies.apply(&bindings, registry, &Rc::downgrade(model))?;
    for &device in &enumerations {
        proxies.enumerate_routes(device);
    }
    for &device in &profile_enumerations {
        proxies.enumerate_profiles(device);
    }
    for write in &writes {
        proxies.write(write);
    }
    if sync {
        let seq = core.sync(0).map_err(setup("sending a sync"))?;
        model.borrow_mut().syncing(seq.seq());
    }

    let mut model = model.borrow_mut();
    model.take_ready();
    if !model.is_ready() || !model.settled() {
        return Ok(Flow::Continue);
    }
    let state = model.snapshot();
    if reported.as_ref() != Some(&state) {
        debug!(
            devices = state.devices.len(),
            streams = state.streams.len(),
            cards = state.cards.len(),
            uses = state.uses.len(),
            sink = ?state.default_output().map(|device| device.name.as_str()),
            source = ?state.default_input().map(|device| device.name.as_str()),
            "state"
        );
        *reported = Some(state.clone());
        if reports.send(Report::State(Box::new(state))).is_err() {
            return Ok(Flow::Stop);
        }
    }
    Ok(Flow::Continue)
}

/// A bound object and its listener. The listener is declared first, so it's dropped first: it
/// unhooks from the proxy before the proxy is destroyed.
struct Bound<P, L> {
    _listener: L,
    proxy: P,
}

/// The proxies bound on the thread, by global id.
#[derive(Default)]
struct Proxies {
    metadata: Option<(u32, Bound<Metadata, MetadataListener>)>,
    nodes: BTreeMap<u32, Bound<Node, NodeListener>>,
    devices: BTreeMap<u32, Bound<DeviceProxy, DeviceListener>>,
}

impl Proxies {
    fn apply(
        &mut self,
        bindings: &Bindings,
        registry: &RegistryRc,
        model: &Weak<RefCell<Model>>,
    ) -> Result<(), Error> {
        self.drop_all(&bindings.dead);
        if let Some(id) = bindings.bind.metadata {
            self.metadata = Some((id, bind_metadata(registry, id, model)?));
        }
        for &id in &bindings.bind.nodes {
            self.nodes.insert(id, bind_node(registry, id, model)?);
        }
        for &id in &bindings.bind.devices {
            self.devices.insert(id, bind_device(registry, id, model)?);
        }
        self.drop_all(&bindings.unbind);
        Ok(())
    }

    fn drop_all(&mut self, objects: &model::Objects) {
        if self
            .metadata
            .as_ref()
            .is_some_and(|(id, _)| Some(*id) == objects.metadata)
        {
            self.metadata = None;
        }
        for id in &objects.nodes {
            self.nodes.remove(id);
        }
        for id in &objects.devices {
            self.devices.remove(id);
        }
    }

    fn enumerate_routes(&self, device: u32) {
        if let Some(bound) = self.devices.get(&device) {
            debug!(device, "reading the device's routes");
            bound
                .proxy
                .enum_params(0, Some(ParamType::Route), 0, u32::MAX);
            bound
                .proxy
                .enum_params(0, Some(ParamType::EnumRoute), 0, u32::MAX);
        }
    }

    fn enumerate_profiles(&self, device: u32) {
        if let Some(bound) = self.devices.get(&device) {
            debug!(device, "reading the device's profiles");
            bound
                .proxy
                .enum_params(0, Some(ParamType::Profile), 0, u32::MAX);
            bound
                .proxy
                .enum_params(0, Some(ParamType::EnumProfile), 0, u32::MAX);
        }
    }

    fn write(&self, write: &Write) {
        match write {
            Write::Node { node, change } => {
                if let Some(bound) = self.nodes.get(node) {
                    debug!(node, ?change, "writing the node's props");
                    set_param(pod::props_write(change).as_deref(), "node props", |pod| {
                        bound.proxy.set_param(ParamType::Props, 0, pod);
                    });
                }
            }
            Write::Route {
                device,
                index,
                route_device,
                change,
            } => {
                if let Some(bound) = self.devices.get(device) {
                    debug!(
                        device,
                        index,
                        route_device,
                        ?change,
                        "writing the device's route"
                    );
                    let bytes = pod::route_write(*index, *route_device, change);
                    set_param(bytes.as_deref(), "device route", |pod| {
                        bound.proxy.set_param(ParamType::Route, 0, pod);
                    });
                }
            }
            Write::Port {
                device,
                index,
                route_device,
            } => {
                if let Some(bound) = self.devices.get(device) {
                    debug!(device, index, route_device, "writing the device's port");
                    let bytes = pod::port_write(*index, *route_device);
                    set_param(bytes.as_deref(), "device port", |pod| {
                        bound.proxy.set_param(ParamType::Route, 0, pod);
                    });
                }
            }
            Write::Profile { device, index } => {
                if let Some(bound) = self.devices.get(device) {
                    debug!(device, index, "writing the device's profile");
                    let bytes = pod::profile_write(*index);
                    set_param(bytes.as_deref(), "device profile", |pod| {
                        bound.proxy.set_param(ParamType::Profile, 0, pod);
                    });
                }
            }
            Write::Metadata {
                metadata,
                key,
                value,
            } => {
                let Some((_, bound)) = self.metadata.as_ref().filter(|(id, _)| id == metadata)
                else {
                    return;
                };
                debug!(key, value, "writing the default metadata");
                bound
                    .proxy
                    .set_property(model::CORE, key, Some(model::JSON), Some(value));
            }
        }
    }
}

/// Hands `apply` the pod `bytes` encode; a write that doesn't encode is logged and skipped.
fn set_param(bytes: Option<&[u8]>, what: &str, apply: impl FnOnce(&Pod)) {
    if let Some(pod) = bytes.and_then(Pod::from_bytes) {
        apply(pod);
    } else {
        warn!(what, "a write that doesn't encode, skipped");
    }
}

fn bind<P: ProxyT>(registry: &RegistryRc, id: u32, type_: ObjectType) -> Result<P, Error> {
    let global: GlobalObject<PropertiesBox> = GlobalObject {
        id,
        permissions: PermissionFlags::empty(),
        type_,
        version: 0,
        props: None,
    };
    registry.bind(&global).map_err(setup("binding an object"))
}

fn bind_node(
    registry: &RegistryRc,
    id: u32,
    model: &Weak<RefCell<Model>>,
) -> Result<Bound<Node, NodeListener>, Error> {
    let node: Node = bind(registry, id, ObjectType::Node)?;
    let listener = node
        .add_listener_local()
        .info({
            let model = Weak::clone(model);
            move |info| {
                if !info.change_mask().contains(NodeChangeMask::PROPS) {
                    return;
                }
                if let Some(props) = info.props() {
                    let info = NodeInfo::read(|key| props.get(key));
                    record(&model, |model| model.node_info(id, info));
                }
            }
        })
        .param({
            let model = Weak::clone(model);
            move |_seq, kind, _index, _next, param| {
                if kind != ParamType::Props {
                    return;
                }
                if let Some(props) = param.and_then(|param| pod::props(param.as_bytes())) {
                    record(&model, |model| model.node_props(id, &props));
                }
            }
        })
        .register();
    node.subscribe_params(&[ParamType::Props]);
    debug!(id, "bound a node");
    Ok(Bound {
        _listener: listener,
        proxy: node,
    })
}

fn bind_device(
    registry: &RegistryRc,
    id: u32,
    model: &Weak<RefCell<Model>>,
) -> Result<Bound<DeviceProxy, DeviceListener>, Error> {
    let device: DeviceProxy = bind(registry, id, ObjectType::Device)?;
    // the routes and profiles are read on every info that changes them, not subscribed to:
    // model::device_info
    let listener = device
        .add_listener_local()
        .info({
            let model = Weak::clone(model);
            move |info| {
                let mask = info.as_raw().change_mask;
                if changed(mask, DeviceChangeMask::PROPS) {
                    let address = info
                        .props()
                        .and_then(|props| model::bluetooth_address(|key| props.get(key)));
                    record(&model, |model| model.device_props(id, address));
                }
                if !changed(mask, DeviceChangeMask::PARAMS) {
                    return;
                }
                let listed: Vec<(ParamType, u32)> = info
                    .params()
                    .iter()
                    .map(|param| (param.id(), param.flags().bits()))
                    .collect();
                // availability changes of unrouted ports flip the enumeration's serial alone
                let route = param_flags(&listed, ParamType::Route, ParamType::EnumRoute);
                let profile = param_flags(&listed, ParamType::Profile, ParamType::EnumProfile);
                record(&model, |model| {
                    model.device_info(id, route);
                    model.device_profile_info(id, profile);
                });
            }
        })
        .param({
            let model = Weak::clone(model);
            move |_seq, kind, index, _next, param| match kind {
                ParamType::Route => {
                    if let Some(route) = param.and_then(|param| pod::route(param.as_bytes())) {
                        record(&model, |model| model.device_route(id, index, route));
                    }
                }
                ParamType::EnumRoute => {
                    if let Some(choice) =
                        param.and_then(|param| pod::route_choice(param.as_bytes()))
                    {
                        record(&model, |model| model.device_route_choice(id, index, choice));
                    }
                }
                ParamType::Profile => {
                    if let Some(index) = param.and_then(|param| pod::profile(param.as_bytes())) {
                        record(&model, |model| model.device_profile(id, index));
                    }
                }
                ParamType::EnumProfile => {
                    if let Some(choice) =
                        param.and_then(|param| pod::profile_choice(param.as_bytes()))
                    {
                        record(&model, |model| {
                            model.device_profile_choice(id, index, choice);
                        });
                    }
                }
                _ => {}
            }
        })
        .register();
    debug!(id, "bound a device");
    Ok(Bound {
        _listener: listener,
        proxy: device,
    })
}

/// The flags of `param` and of its enumeration `enumerated` among the params a device's info
/// lists; `None` when it doesn't list `param`.
fn param_flags(
    listed: &[(ParamType, u32)],
    param: ParamType,
    enumerated: ParamType,
) -> Option<ParamFlags> {
    let flags = |kind| {
        listed
            .iter()
            .find(|&&(listed, _)| listed == kind)
            .map(|&(_, flags)| flags)
    };
    Some(ParamFlags {
        param: flags(param)?,
        enumerated: flags(enumerated).unwrap_or(0),
    })
}

/// Whether the raw change mask of a device's info has `flag`. Read raw: pipewire-rs's
/// `change_mask()` panics on a bit it doesn't know, and inside PipeWire's C callback that aborts.
fn changed(change_mask: u64, flag: DeviceChangeMask) -> bool {
    DeviceChangeMask::from_bits_retain(change_mask).contains(flag)
}

fn bind_metadata(
    registry: &RegistryRc,
    id: u32,
    model: &Weak<RefCell<Model>>,
) -> Result<Bound<Metadata, MetadataListener>, Error> {
    let metadata: Metadata = bind(registry, id, ObjectType::Metadata)?;
    let listener = metadata
        .add_listener_local()
        .property({
            let model = Weak::clone(model);
            move |subject, key, kind, value| {
                record(&model, |model| {
                    model.metadata_property(subject, key, kind, value);
                });
                0
            }
        })
        .register();
    debug!(id, "bound the default metadata");
    Ok(Bound {
        _listener: listener,
        proxy: metadata,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_change_mask_with_a_bit_pipewire_rs_doesnt_know_is_read() {
        let unknown = 1 << 40;
        let params = DeviceChangeMask::PARAMS.bits();
        // what DeviceInfoRef::change_mask expects to succeed
        assert_eq!(DeviceChangeMask::from_bits(params | unknown), None);
        assert!(changed(params | unknown, DeviceChangeMask::PARAMS));
        assert!(!changed(
            DeviceChangeMask::PROPS.bits() | unknown,
            DeviceChangeMask::PARAMS
        ));
        assert!(changed(
            DeviceChangeMask::PROPS.bits() | unknown,
            DeviceChangeMask::PROPS
        ));
    }

    #[test]
    fn a_write_is_applied_when_it_encodes_and_skipped_when_it_does_not() {
        use std::cell::Cell;

        let applied = Cell::new(0);
        let apply = |_: &Pod| applied.set(applied.get() + 1);
        set_param(pod::profile_write(3).as_deref(), "device profile", apply);
        assert_eq!(applied.get(), 1);
        set_param(None, "device profile", apply);
        set_param(Some(&[]), "device profile", apply);
        assert_eq!(applied.get(), 1, "no bytes and an empty pod are skipped");
    }

    #[test]
    fn a_params_flags_and_its_enumerations_are_kept_apart() {
        let listed = [
            (ParamType::Route, 6),
            (ParamType::EnumRoute, 7),
            (ParamType::Profile, 2),
        ];
        assert_eq!(
            param_flags(&listed, ParamType::Route, ParamType::EnumRoute),
            Some(ParamFlags {
                param: 6,
                enumerated: 7
            })
        );
        assert_eq!(
            param_flags(&listed, ParamType::Profile, ParamType::EnumProfile),
            Some(ParamFlags {
                param: 2,
                enumerated: 0
            }),
            "an enumeration the device doesn't list has no flags"
        );
        assert_eq!(
            param_flags(&listed[1..2], ParamType::Route, ParamType::EnumRoute),
            None,
            "an enumeration without its param says nothing"
        );
    }
}
