//! The [`Bluetooth`] service: BlueZ's adapters and devices, discovery and the pairing agent. It
//! follows the objects through the property mirror only while the windows need them.
//!
//! **What holds the actor up:** the user's operations on an adapter or device go out on calls of
//! their own, ordered per target ([`Ctx::spawn_in`]), so none of them waits for BlueZ's answer.
//! Pairing waits for the agent's question on a call of its own, and discovery's calls go out on a
//! `JoinSet`, so that ending discovery can wait for one that is still starting. What runs on the
//! actor, each call bounded by the 5 s timeout, so that actions and signals wait for it:
//!
//! - the start;
//! - the hold that follows the objects (`GetManagedObjects`);
//! - the agent's registration;
//! - an action that names an object while nothing follows them, which reads the objects once.
//!
//! Ending discovery waits at most 500 ms for BlueZ.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::future::{Future, poll_fn};
use std::io;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::{Attempt, Ctx, Done, Failure, Needs, RetryWhen, Service, Surface, Work};
use atria_core::error_chain;
use atria_dbus::{Bus, Changes, Mirror, Name, Owners};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio::time::timeout;
use tracing::{debug, warn};
use zbus::names::OwnedUniqueName;
use zbus::{Connection, ObjectPath, OwnedObjectPath};

use crate::Error;
use crate::agent::{self, Agent, AgentEvent, Answer};
use crate::bluez::{self, BLUEZ, Remote};
use crate::objects::{AdapterProperties, DeviceProperties, Interface, Objects};
use crate::rfkill::{self, RfkillDevice, RfkillSource};
use crate::state::{
    Address, BluetoothFailureReason, BluetoothState, DeviceId, Operation, RequestId, RequestKind,
};
use crate::view::{
    Accept, BluetoothDiscovery, BluetoothPairingAgent, BluetoothView, EnterPasskey, EnterPinCode,
    Forget, Pair, Reject, SetAlias, SetBlocked, SetConnected, SetDiscoverable, SetPowered,
    SetTrusted, device_id, passkey, request_id,
};

/// Questions from BlueZ: a few at a time.
const AGENT_QUEUE: usize = 16;
const RFKILL: &str = "/dev/rfkill";
/// Where BlueZ serves its object manager.
const ROOT: &str = "/";
/// A stopping discovery gets this long to end; closing the connection ends it too.
const STOP_DISCOVERY: Duration = Duration::from_millis(500);
/// A socket that stands in for `/dev/rfkill`.
const RFKILL_VARIABLE: &str = "ATRIA_TEST_RFKILL";

/// Where the service finds its backends. Each is explicit, so that a test can't reach the real
/// ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the bus BlueZ is on, the system bus.
    pub system_bus: String,
    /// Where rfkill blocks are read and lifted.
    pub rfkill: RfkillSource,
}

impl Backends {
    /// The machine's own: the system bus at `$DBUS_SYSTEM_BUS_ADDRESS` or, where that's unset, the
    /// standard address; and `/dev/rfkill`, or the Unix socket `$ATRIA_TEST_RFKILL` names. A test
    /// session sets it, so that it can't lift a soft block of the machine's radios.
    #[must_use]
    pub fn system() -> Self {
        Self::from_environment(|name| std::env::var_os(name))
    }

    fn from_environment(var: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            system_bus: atria_dbus::system_bus_address(),
            rfkill: var(RFKILL_VARIABLE).map_or_else(
                || RfkillSource::Device(RFKILL.into()),
                |socket| RfkillSource::Socket(socket.into()),
            ),
        }
    }
}

/// The service's backends and the number of the last pairing question. A clone shares that
/// number, so the runs a clone starts don't repeat ids.
#[derive(Debug, Clone)]
pub struct BluetoothConfig {
    backends: Backends,
    last_request: Arc<AtomicU64>,
}

impl BluetoothConfig {
    /// The config for `backends`, usually [`Backends::system`].
    #[must_use]
    pub fn new(backends: Backends) -> Self {
        Self {
            backends,
            last_request: Arc::new(AtomicU64::new(0)),
        }
    }
}

/// What a call to BlueZ is about. Calls for one target run in order and a newer one replaces one
/// that waits, so a target ends at the last value asked; calls for different targets run at once.
///
/// Different operations on one object are different targets, so a pairing that waits for a
/// question holds nothing else on the device up.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Lane {
    /// An operation on an adapter.
    Adapter(Address, Operation),
    /// An operation on a device.
    Device(DeviceId, Operation),
}

/// BlueZ's adapters and devices, the discovery of new devices and the pairing agent.
///
/// A run connects to the system bus, follows who owns `org.bluez` and serves the pairing agent's
/// object. BlueZ isn't started through D-Bus activation: systemd starts it when an adapter
/// appears.
///
/// Fails with:
///
/// - [`Error::NoBluez`], [`Error::BluezGone`] and [`Error::NoAdapter`]:
///   [`Recovery::Unavailable`](atria_core::Recovery), until BlueZ runs with an adapter;
/// - every other error, such as a bus that closes the connection:
///   [`Recovery::Retry`](atria_core::Recovery).
pub struct Bluetooth {
    bus: Bus,
    owners: Owners,
    mirror: Mirror,
    /// The unique name of the process that owns BlueZ's name.
    bluez: OwnedUniqueName,
    /// Whether the mirror follows BlueZ's objects: while a counting window reads them or an
    /// element needs them. The state is published only then.
    followed: bool,
    /// The number of the last pairing question, across runs.
    last_request: Arc<AtomicU64>,
    /// The agent's questions.
    agent_events: mpsc::Receiver<AgentEvent>,
    rfkill: Option<RfkillDevice>,
    /// The calls that start and stop discovery.
    discovery_calls: JoinSet<Discovered>,
    /// The latest operation started on each adapter or device, while it runs, with its call.
    operations: HashMap<OwnedObjectPath, (u64, Operation)>,
    /// The number of the last operation started.
    last_call: u64,
    /// This service's discovery, by adapter.
    sessions: HashMap<OwnedObjectPath, Session>,
    request: Option<Pending>,
    /// Whether discovery is wanted.
    discovery: bool,
}

impl fmt::Debug for Bluetooth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bluetooth")
            .field("bluez", &self.bluez)
            .field("followed", &self.followed)
            .finish_non_exhaustive()
    }
}

/// A discovery session of this service on one adapter.
#[derive(Debug, Default)]
struct Session {
    /// BlueZ runs it.
    held: bool,
    /// A call starting or stopping it is out.
    busy: bool,
    /// Starting it failed; tried again once it's wanted anew or the adapter was off.
    failed: bool,
}

/// What discovery on an adapter needs next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Start,
    Stop,
}

impl Session {
    /// Brings the session in line with the adapter and with whether discovery is wanted: the step
    /// to take, if any. Only an adapter that's on discovers.
    fn settle(&mut self, powered: bool, wanted: bool) -> Option<Step> {
        // BlueZ ends every discovery of an adapter turned off
        if !powered && !self.busy {
            *self = Self::default();
        }
        let wanted = powered && wanted;
        if self.busy || self.failed || wanted == self.held {
            return None;
        }
        Some(if wanted { Step::Start } else { Step::Stop })
    }
}

/// The steps discovery needs on every adapter, `(path, powered)`, creating the sessions of those
/// that came and dropping those of the adapters that went.
fn discovery_steps<'a>(
    sessions: &mut HashMap<OwnedObjectPath, Session>,
    adapters: impl Iterator<Item = (&'a OwnedObjectPath, bool)>,
    wanted: bool,
) -> Vec<(OwnedObjectPath, Step)> {
    let adapters: Vec<_> = adapters.collect();
    sessions.retain(|path, _| adapters.iter().any(|(adapter, _)| adapter == &path));
    adapters
        .into_iter()
        .filter_map(|(path, powered)| {
            let step = sessions
                .entry(path.clone())
                .or_default()
                .settle(powered, wanted)?;
            Some((path.clone(), step))
        })
        .collect()
}

/// The pairing agent's question, while it's waiting.
#[derive(Debug)]
struct Pending {
    id: RequestId,
    device: OwnedObjectPath,
    kind: RequestKind,
    answer: Option<oneshot::Sender<Answer>>,
    /// The mirror has had the device: BlueZ announces a device and asks about it from two
    /// connections' queues, so the question may come first.
    known: bool,
}

/// How an operation on an adapter or device ended.
#[derive(Debug)]
struct Operated {
    path: OwnedObjectPath,
    operation: Operation,
    /// The call it was, to tell the latest operation on the object from an earlier one.
    call: u64,
    result: Result<(), Failure<BluetoothFailureReason>>,
    /// The action's attempt, which ends with the operation.
    pending: Attempt<BluetoothFailureReason>,
}

/// How a call that starts or stops discovery ended.
#[derive(Debug)]
struct Discovered {
    adapter: OwnedObjectPath,
    start: bool,
    result: Result<(), Failure<BluetoothFailureReason>>,
}

impl Service for Bluetooth {
    const NAME: &'static str = "bluetooth";
    type Config = BluetoothConfig;
    type State = BluetoothState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<BluetoothView>()
            .failure::<BluetoothFailureReason>()
            .action(Self::set_powered)
            .action(Self::set_discoverable)
            .action(Self::pair)
            .action(Self::trust)
            .action(Self::set_alias)
            .action(Self::set_blocked)
            .action(Self::set_connected)
            .action(Self::forget)
            .action(Self::accept)
            .action(Self::reject)
            .action(Self::enter_passkey)
            .action(Self::enter_pin_code)
            .activity::<BluetoothPairingAgent>()
            .activity::<BluetoothDiscovery>();
    }

    async fn start(config: &BluetoothConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let bus = Bus::connect(&config.backends.system_bus)
            .await
            .map_err(Error::Bus)?;
        let (events, agent_events) = mpsc::channel(AGENT_QUEUE);
        bus.connection()
            .object_server()
            .at(agent::PATH, Agent::new(events))
            .await
            .map_err(|source| Error::RegisterAgent(Box::new(source)))?;
        // follows the owner before the mirror subscribes, so a BlueZ that leaves in between ends
        // the run
        let owners = Owners::follow(&bus, &[Name::Exact(BLUEZ)])
            .await
            .map_err(Error::Bus)?;
        let bluez = owners.owner(BLUEZ).cloned().ok_or(Error::NoBluez)?;
        let rfkill = RfkillDevice::open(&config.backends.rfkill)
            .inspect_err(|error| warn!(%error, "can't read rfkill; the radio's block is unknown"))
            .ok();
        let mut bluetooth = Self {
            mirror: mirror(&bus),
            bus,
            owners,
            bluez,
            followed: false,
            last_request: Arc::clone(&config.last_request),
            agent_events,
            rfkill,
            discovery_calls: JoinSet::new(),
            operations: HashMap::new(),
            last_call: 0,
            sessions: HashMap::new(),
            request: None,
            discovery: false,
        };
        // the first state is read once; what follows the objects is up to the windows
        let objects = bluetooth.objects_now().await?;
        if objects.adapters.is_empty() {
            return Err(Error::NoAdapter);
        }
        ctx.publish(bluetooth.snapshot(&objects));
        Ok(bluetooth)
    }

    /// The owners of BlueZ's name, the mirror, the agent's questions and the discovery's calls,
    /// always. The rest only while needed: the objects while a counting window reads them or
    /// discovery or the agent is placed, rfkill while a window reads it and `/dev/rfkill` is open,
    /// discovery while it is placed, and the agent while it is placed, keyed by BlueZ's owner,
    /// which a restarted BlueZ doesn't have it registered with.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events(
            "owners",
            |bluetooth| &mut bluetooth.owners,
            Self::owner_moved,
        )
        .events(
            "mirror",
            |bluetooth| &mut bluetooth.mirror,
            Self::mirror_changed,
        )
        .events(
            "agent-questions",
            |bluetooth| &mut bluetooth.agent_events,
            Self::agent_event,
        )
        .events(
            "discovery-calls",
            |bluetooth| &mut bluetooth.discovery_calls,
            Self::discovery_done,
        );
        if Self::follows_objects(needs) {
            work.hold("objects", Self::follow_objects, Self::unfollow_objects);
        }
        if needs.reads(BluetoothView::RFKILL) && self.rfkill.is_some() {
            work.poll(
                "rfkill",
                |bluetooth: &mut Self, cx: &mut Context<'_>| match bluetooth.rfkill.as_mut() {
                    Some(rfkill) => rfkill.poll_changed(cx),
                    None => Poll::Pending,
                },
                Self::rfkill_changed,
            );
        }
        if needs.placed::<BluetoothDiscovery>().is_some() {
            work.hold("discovery", Self::start_discovery, Self::stop_discovery);
        }
        if needs.placed::<BluetoothPairingAgent>().is_some() {
            work.hold_for(
                "agent",
                self.bluez.clone(),
                Self::register_agent,
                Self::unregister_agent,
            );
        }
        work
    }

    fn retry_when(config: &BluetoothConfig, _cause: &Error) -> RetryWhen {
        RetryWhen::from_future(adapter_appears(config.backends.system_bus.clone()))
    }
}

/// Resolves once BlueZ is on the bus at `address` with an adapter.
async fn adapter_appears(address: String) -> Result<(), Error> {
    let bus = Bus::connect(&address).await.map_err(Error::Bus)?;
    let mut owners = Owners::follow(&bus, &[Name::Exact(BLUEZ)])
        .await
        .map_err(Error::Bus)?;
    let mut mirror = mirror(&bus);
    let mut followed: Option<OwnedUniqueName> = None;
    loop {
        let owner = owners.owner(BLUEZ).cloned();
        if owner != followed {
            if let Some(old) = &followed {
                mirror.forget(old.inner());
            }
            if let Some(owner) = &owner {
                mirror
                    .manage(owner.inner(), &root(), &names())
                    .await
                    .map_err(Error::Bus)?;
            }
            followed = owner;
        }
        if let Some(owner) = &followed {
            mirror.settle().await.map_err(Error::Bus)?;
            if !Objects::read(&mirror, owner.inner()).adapters.is_empty() {
                return Ok(());
            }
        }
        tokio::select! {
            moved = poll_fn(|cx| owners.poll_changed(cx)) => {
                moved.map_err(Error::Bus)?;
            }
            changes = poll_fn(|cx| mirror.poll_changed(cx)) => {
                changes.map_err(Error::Bus)?;
            }
        }
    }
}

impl Bluetooth {
    async fn set_powered(
        &mut self,
        SetPowered {
            adapter_id,
            powered,
        }: SetPowered,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some((address, path, properties)) = self.adapter(&adapter_id).await? else {
            return Ok(());
        };
        if properties.powered == powered && !self.operations.contains_key(&path) {
            return Ok(());
        }
        // the device isn't polled while no window reads the block
        self.refresh_rfkill(ctx);
        let unblock = if powered {
            self.rfkill
                .as_ref()
                .filter(|rfkill| rfkill.state().soft_blocked)
                .and_then(RfkillDevice::writer)
        } else {
            None
        };
        let operation = if powered {
            Operation::PowerOn
        } else {
            Operation::PowerOff
        };
        let remote = self.remote(path.clone());
        // one target for on and off, so the last value asked is the last one written
        self.operate(
            Lane::Adapter(address, Operation::PowerOn),
            path,
            operation,
            async move {
                if let Some(writer) = unblock {
                    unblock_radio(writer).await;
                }
                remote
                    .set(Interface::Adapter, "Powered", powered)
                    .await
                    .map_err(|error| bluez::failure(&error))
            },
            ctx,
        );
        Ok(())
    }

    async fn set_discoverable(
        &mut self,
        SetDiscoverable {
            adapter_id,
            discoverable,
        }: SetDiscoverable,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some((address, path, properties)) = self.adapter(&adapter_id).await? else {
            return Ok(());
        };
        if properties.discoverable == discoverable && !self.operations.contains_key(&path) {
            return Ok(());
        }
        let remote = self.remote(path.clone());
        self.operate(
            Lane::Adapter(address, Operation::SetDiscoverable),
            path,
            Operation::SetDiscoverable,
            async move {
                remote
                    .set(Interface::Adapter, "Discoverable", discoverable)
                    .await
                    .map_err(|error| bluez::failure(&error))
            },
            ctx,
        );
        Ok(())
    }

    async fn pair(
        &mut self,
        Pair { device_id }: Pair,
        ctx: &mut Ctx<Self>,
    ) -> Done<BluetoothFailureReason, Error> {
        let Some((id, path, _)) = self.device(&device_id).await? else {
            return Err(Failure::new(BluetoothFailureReason::NotFound, "no such device").into());
        };
        let remote = self.remote(path.clone());
        self.operate(
            Lane::Device(id, Operation::Pair),
            path,
            Operation::Pair,
            async move { remote.pair().await },
            ctx,
        );
        Ok(())
    }

    async fn trust(
        &mut self,
        SetTrusted { device_id, trusted }: SetTrusted,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some((id, path, _)) = self.device(&device_id).await? else {
            return Ok(());
        };
        let remote = self.remote(path.clone());
        self.operate(
            Lane::Device(id, Operation::Trust),
            path,
            Operation::Trust,
            async move {
                remote
                    .set(Interface::Device, "Trusted", trusted)
                    .await
                    .map_err(|error| bluez::failure(&error))
            },
            ctx,
        );
        Ok(())
    }

    async fn set_alias(
        &mut self,
        SetAlias { adapter_id, alias }: SetAlias,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some((address, path, properties)) = self.adapter(&adapter_id).await? else {
            return Ok(());
        };
        // an empty alias restores the system's name, which is the alias while none is set
        let shown = if alias.is_empty() {
            &properties.name
        } else {
            &alias
        };
        if properties.alias == *shown && !self.operations.contains_key(&path) {
            return Ok(());
        }
        let remote = self.remote(path.clone());
        self.operate(
            Lane::Adapter(address, Operation::SetAlias),
            path,
            Operation::SetAlias,
            async move {
                remote
                    .set(Interface::Adapter, "Alias", alias)
                    .await
                    .map_err(|error| bluez::failure(&error))
            },
            ctx,
        );
        Ok(())
    }

    async fn set_blocked(
        &mut self,
        SetBlocked { device_id, blocked }: SetBlocked,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some((id, path, properties)) = self.device(&device_id).await? else {
            return Ok(());
        };
        if properties.blocked == blocked && !self.operations.contains_key(&path) {
            return Ok(());
        }
        let operation = if blocked {
            Operation::Block
        } else {
            Operation::Unblock
        };
        let remote = self.remote(path.clone());
        self.operate(
            Lane::Device(id, Operation::Block),
            path,
            operation,
            async move {
                remote
                    .set(Interface::Device, "Blocked", blocked)
                    .await
                    .map_err(|error| bluez::failure(&error))
            },
            ctx,
        );
        Ok(())
    }

    async fn set_connected(
        &mut self,
        SetConnected {
            device_id,
            connected,
        }: SetConnected,
        ctx: &mut Ctx<Self>,
    ) -> Done<BluetoothFailureReason, Error> {
        let Some((id, path, properties)) = self.device(&device_id).await? else {
            return Err(Failure::new(BluetoothFailureReason::NotFound, "no such device").into());
        };
        // as asked, with no operation on its way to the opposite
        if properties.connected == connected && !self.operations.contains_key(&path) {
            return Ok(());
        }
        let operation = if connected {
            Operation::Connect
        } else {
            Operation::Disconnect
        };
        let remote = self.remote(path.clone());
        // one target for connecting and disconnecting, so the last value asked is the last one
        // written
        self.operate(
            Lane::Device(id, Operation::Connect),
            path,
            operation,
            async move {
                if connected {
                    remote.connect().await
                } else {
                    remote
                        .call(Interface::Device, "Disconnect", &())
                        .await
                        .map_err(|error| bluez::failure(&error))
                }
            },
            ctx,
        );
        Ok(())
    }

    async fn forget(
        &mut self,
        Forget { device_id: text }: Forget,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some(id) = device_id(&text) else {
            debug!(device = text, "not a device id, dropped an action");
            return Ok(());
        };
        let objects = self.objects_now().await?;
        let Some((path, properties)) = objects.device_entry(id) else {
            debug!(device = %id, "no such device, dropped an action");
            return Ok(());
        };
        let adapter = self.remote(properties.adapter.clone());
        let removed = path.clone();
        let call = removed.clone();
        self.operate(
            Lane::Device(id, Operation::Forget),
            removed,
            Operation::Forget,
            async move {
                adapter
                    .call(Interface::Adapter, "RemoveDevice", &(&call,))
                    .await
                    .map_err(|error| bluez::failure(&error))
            },
            ctx,
        );
        Ok(())
    }

    fn accept(&mut self, Accept { request_id: id }: Accept, ctx: &mut Ctx<Self>) {
        if let Some(request) = request_id(&id) {
            self.answer(request, Answer::Accept, ctx);
        }
    }

    fn reject(&mut self, Reject { request_id: id }: Reject, ctx: &mut Ctx<Self>) {
        if let Some(request) = request_id(&id) {
            self.answer(request, Answer::Reject, ctx);
        }
    }

    /// An answer that isn't a passkey sends nothing, and the question stays open.
    fn enter_passkey(
        &mut self,
        EnterPasskey {
            request_id: id,
            passkey: typed,
        }: EnterPasskey,
        ctx: &mut Ctx<Self>,
    ) {
        if let (Some(request), Some(passkey)) = (request_id(&id), passkey(typed.expose())) {
            self.answer(request, Answer::Passkey(passkey), ctx);
        }
    }

    /// A code BlueZ would refuse sends nothing, and the question stays open: a refused code fails
    /// the whole pairing.
    fn enter_pin_code(
        &mut self,
        EnterPinCode {
            request_id: id,
            pin_code,
        }: EnterPinCode,
        ctx: &mut Ctx<Self>,
    ) {
        if let Some(request) = request_id(&id)
            && agent::valid_pin_code(pin_code.expose())
        {
            self.answer(request, Answer::PinCode(pin_code.expose().to_owned()), ctx);
        }
    }

    /// Whether the mirror follows BlueZ's objects: a counting window reads what they make, or
    /// discovery and the agent, which need them, are placed.
    fn follows_objects(needs: &Needs<Self>) -> bool {
        [
            BluetoothView::ADAPTERS,
            BluetoothView::ADAPTER,
            BluetoothView::DEVICES,
            BluetoothView::DISCOVERING,
        ]
        .into_iter()
        .any(|property| needs.reads(property))
            || needs.placed::<BluetoothDiscovery>().is_some()
            || needs.placed::<BluetoothPairingAgent>().is_some()
    }

    fn connection(&self) -> &Connection {
        self.bus.connection()
    }

    fn objects(&self) -> Objects {
        Objects::read(&self.mirror, self.bluez.inner())
    }

    /// BlueZ's objects as they are now: the mirror's while it follows them, else read once.
    async fn objects_now(&mut self) -> Result<Objects, Error> {
        if self.followed {
            return Ok(self.objects());
        }
        self.mirror
            .manage(self.bluez.inner(), &root(), &names())
            .await
            .map_err(Error::Bus)?;
        let settled = self.mirror.settle().await;
        let objects = self.objects();
        self.mirror.forget(self.bluez.inner());
        settled.map_err(Error::Bus)?;
        Ok(objects)
    }

    fn remote(&self, path: OwnedObjectPath) -> Remote {
        Remote {
            connection: self.connection().clone(),
            bluez: self.bluez.clone(),
            path,
        }
    }

    /// The adapter an id names, with its path.
    async fn adapter(
        &mut self,
        id: &str,
    ) -> Result<Option<(Address, OwnedObjectPath, AdapterProperties)>, Error> {
        let Ok(address) = id.parse::<Address>() else {
            debug!(id, "not an adapter id, dropped an action");
            return Ok(None);
        };
        let objects = self.objects_now().await?;
        let Some((path, properties)) = objects.adapter_entry(address) else {
            debug!(%address, "no such adapter, dropped an action");
            return Ok(None);
        };
        Ok(Some((address, path.clone(), properties.clone())))
    }

    /// The device an id names, with its path and properties.
    async fn device(
        &mut self,
        id: &str,
    ) -> Result<Option<(DeviceId, OwnedObjectPath, DeviceProperties)>, Error> {
        let Some(id) = device_id(id) else {
            debug!(id, "not a device id, dropped an action");
            return Ok(None);
        };
        let objects = self.objects_now().await?;
        let Some((path, properties)) = objects.device_entry(id) else {
            debug!(device = %id, "no such device, dropped an action");
            return Ok(None);
        };
        Ok(Some((id, path.clone(), properties.clone())))
    }

    /// Runs `call` as the latest operation on the object at `path`, unless that object is
    /// running the same operation already, which the action's attempt joins. The attempt ends
    /// with the call.
    fn operate(
        &mut self,
        target: Lane,
        path: OwnedObjectPath,
        operation: Operation,
        call: impl Future<Output = Result<(), Failure<BluetoothFailureReason>>> + Send + 'static,
        ctx: &mut Ctx<Self>,
    ) {
        if self
            .operations
            .get(&path)
            .is_some_and(|&(_, running)| running == operation && !operation.takes_value())
        {
            debug!(%path, ?operation, "running already, dropped an action");
            return;
        }
        self.last_call = self.last_call.wrapping_add(1);
        let id = self.last_call;
        self.operations.insert(path.clone(), (id, operation));
        let pending = ctx.attempt();
        ctx.spawn_in(
            target,
            async move {
                Operated {
                    path,
                    operation,
                    call: id,
                    result: call.await,
                    pending,
                }
            },
            Self::operated,
        );
        self.refresh(ctx);
    }

    /// An operation ended, and with it its attempt; one that a later operation on the object
    /// superseded is only logged.
    fn operated(&mut self, done: Operated, ctx: &mut Ctx<Self>) {
        let Operated {
            path,
            operation,
            call,
            result,
            pending,
        } = done;
        if operation == Operation::Pair {
            self.request
                .take_if(|pending| pending.device == path && pending.kind.is_display());
        }
        if self
            .operations
            .get(&path)
            .is_none_or(|&(latest, _)| latest != call)
        {
            debug!(%path, ?operation, ?result, "a superseded operation ended");
        } else {
            self.operations.remove(&path);
            if let Err(failure) = &result {
                warn!(%path, ?operation, ?failure, "failed");
            }
        }
        pending.end(result);
        self.refresh(ctx);
    }

    /// Brings what the actor keeps about objects in line with them, and discovery with what's
    /// wanted.
    fn settle(&mut self, objects: &Objects) {
        self.operations.retain(|path, _| objects.contains(path));
        if let Some(pending) = &mut self.request {
            let device = objects.devices.get(&pending.device);
            pending.known |= device.is_some();
            let ended = match device {
                None => pending.known,
                Some(device) => pending.kind.is_display() && device.paired,
            };
            if ended {
                debug!(request = %pending.id, "the agent's question ended with its pairing");
                self.request = None;
            }
        }

        let steps = discovery_steps(
            &mut self.sessions,
            objects
                .adapters
                .iter()
                .map(|(path, adapter)| (path, adapter.powered)),
            self.discovery,
        );
        for (path, step) in steps {
            let remote = self.remote(path.clone());
            let start = step == Step::Start;
            debug!(%path, start, "discovery");
            let adapter = path.clone();
            self.discovery_calls.spawn(async move {
                let result = if start {
                    remote.start_discovery().await
                } else {
                    remote
                        .call(Interface::Adapter, "StopDiscovery", &())
                        .await
                        .map_err(|error| bluez::failure(&error))
                };
                Discovered {
                    adapter,
                    start,
                    result,
                }
            });
            if let Some(session) = self.sessions.get_mut(&path) {
                session.busy = true;
            }
        }
    }

    /// Publishes the state made of `objects`; nothing while the objects aren't followed, as
    /// there's nothing current to make it of.
    fn publish(&self, objects: &Objects, ctx: &mut Ctx<Self>) {
        if self.followed {
            ctx.publish(self.snapshot(objects));
        }
    }

    fn snapshot(&self, objects: &Objects) -> BluetoothState {
        objects.state(
            |path| self.operations.contains_key(path),
            self.rfkill.as_ref().map(RfkillDevice::state),
            self.request
                .as_ref()
                .map(|pending| (pending.id, &pending.device, &pending.kind)),
        )
    }

    /// Settles and publishes after a change of what the actor itself keeps.
    fn refresh(&mut self, ctx: &mut Ctx<Self>) {
        if self.followed {
            let objects = self.objects();
            self.settle(&objects);
            self.publish(&objects, ctx);
        }
    }

    fn owner_moved(
        &mut self,
        moved: Result<BTreeSet<String>, atria_dbus::Error>,
        _ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        moved.map_err(Error::Bus)?;
        if self.owners.owner(BLUEZ) == Some(&self.bluez) {
            Ok(())
        } else {
            Err(Error::BluezGone)
        }
    }

    fn mirror_changed(
        &mut self,
        changes: Result<Changes, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        changes.map_err(Error::Bus)?;
        if !self.followed {
            return Ok(());
        }
        let objects = self.objects();
        if objects.adapters.is_empty() {
            return Err(Error::NoAdapter);
        }
        self.settle(&objects);
        self.publish(&objects, ctx);
        Ok(())
    }

    /// While a window needs the objects: they are followed, and read again for the state.
    async fn follow_objects(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.mirror
            .manage(self.bluez.inner(), &root(), &names())
            .await
            .map_err(Error::Bus)?;
        self.mirror.settle().await.map_err(Error::Bus)?;
        self.followed = true;
        let objects = self.objects();
        if objects.adapters.is_empty() {
            return Err(Error::NoAdapter);
        }
        self.settle(&objects);
        self.publish(&objects, ctx);
        Ok(())
    }

    /// No window needs them any more, or the run ends.
    fn unfollow_objects(&mut self, _ctx: &mut Ctx<Self>) {
        self.followed = false;
        self.mirror.forget(self.bluez.inner());
    }

    /// The radio's block changed: it goes into the published state in place, since the objects
    /// may not be followed.
    fn rfkill_changed(&mut self, changed: io::Result<()>, ctx: &mut Ctx<Self>) {
        if let Err(error) = changed {
            warn!(%error, "rfkill stopped working; the radio's block is unknown");
            self.rfkill = None;
        }
        self.publish_rfkill(ctx);
    }

    /// Brings the radio's block up to date, as the device isn't polled while nothing reads it.
    fn refresh_rfkill(&mut self, ctx: &mut Ctx<Self>) {
        let Some(rfkill) = self.rfkill.as_mut() else {
            return;
        };
        match rfkill.refresh() {
            Ok(true) => self.publish_rfkill(ctx),
            Ok(false) => {}
            Err(error) => self.rfkill_changed(Err(error), ctx),
        }
    }

    fn publish_rfkill(&self, ctx: &mut Ctx<Self>) {
        let rfkill = self.rfkill.as_ref().map(RfkillDevice::state);
        ctx.update(|state| state.rfkill = rfkill);
    }

    /// Discovery is wanted: every adapter that's on starts it, and one that failed to is asked
    /// anew.
    fn start_discovery(&mut self, ctx: &mut Ctx<Self>) {
        self.discovery = true;
        for session in self.sessions.values_mut() {
            session.failed = false;
        }
        self.refresh(ctx);
    }

    /// Discovery isn't wanted any more, or the run ends: BlueZ's discovery ends before the actor
    /// goes on, as it takes airtime from Bluetooth audio.
    async fn stop_discovery(&mut self, ctx: &mut Ctx<Self>) {
        self.discovery = false;
        // BlueZ reports `Discovering` before it answers StartDiscovery, so a start can still be in
        // flight; its session isn't held until the answer is in
        let _settled = timeout(STOP_DISCOVERY, async {
            while self.sessions.values().any(|session| session.busy) {
                let Some(joined) = self.discovery_calls.join_next().await else {
                    break;
                };
                self.discovered(joined);
            }
        })
        .await;
        for (path, session) in &mut self.sessions {
            if !session.held {
                continue;
            }
            session.held = false;
            let remote = Remote {
                connection: self.bus.connection().clone(),
                bluez: self.bluez.clone(),
                path: path.clone(),
            };
            match timeout(
                STOP_DISCOVERY,
                remote.call(Interface::Adapter, "StopDiscovery", &()),
            )
            .await
            {
                Ok(Ok(())) => debug!(%path, "stopped discovery"),
                Ok(Err(error)) => debug!(%path, error = error_chain(&error), "stopping discovery"),
                Err(_elapsed) => debug!(%path, "BlueZ didn't stop discovery in time"),
            }
        }
        self.refresh(ctx);
    }

    fn discovery_done(&mut self, joined: Result<Discovered, JoinError>, ctx: &mut Ctx<Self>) {
        self.discovered(joined);
        self.refresh(ctx);
    }

    /// A discovery call ended: the session is held if the start went through, and a failure is
    /// logged.
    fn discovered(&mut self, joined: Result<Discovered, JoinError>) {
        let Discovered {
            adapter,
            start,
            result,
        } = match joined {
            Ok(done) => done,
            Err(error) => {
                warn!(%error, "a discovery call's task failed");
                for session in self.sessions.values_mut() {
                    session.busy = false;
                }
                return;
            }
        };
        let session = self.sessions.entry(adapter.clone()).or_default();
        session.busy = false;
        session.held = start && result.is_ok();
        if let Err(failure) = result {
            warn!(%adapter, start, ?failure, "discovery failed");
            session.failed = start;
        }
    }

    /// Registers the agent with BlueZ as its default, which answers the pairings that devices
    /// start too.
    async fn register_agent(
        &mut self,
        owner: &OwnedUniqueName,
        _ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        bluez::register_agent(self.connection(), owner)
            .await
            .map_err(|source| Error::RegisterAgent(Box::new(source)))?;
        if let Err(error) = bluez::request_default_agent(self.connection(), owner).await {
            // pairings this service starts still reach the agent
            warn!(
                error = error_chain(&error),
                "BlueZ didn't make the agent its default"
            );
        }
        Ok(())
    }

    /// Takes the agent back, so BlueZ stops asking it; the question that waits ends cancelled.
    async fn unregister_agent(&mut self, owner: &OwnedUniqueName, ctx: &mut Ctx<Self>) {
        self.request = None;
        self.refresh(ctx);
        if let Err(error) = bluez::unregister_agent(self.connection(), owner).await {
            debug!(
                error = error_chain(&error),
                "BlueZ didn't take the agent back"
            );
        }
    }

    fn agent_event(&mut self, event: AgentEvent, ctx: &mut Ctx<Self>) {
        match event {
            AgentEvent::Request {
                device,
                kind,
                answer,
            } => {
                // a passkey shown while it's typed comes again with each key: the same question
                let id = match &self.request {
                    Some(pending)
                        if pending.device == device
                            && pending.kind.is_display()
                            && kind.is_display() =>
                    {
                        pending.id
                    }
                    _ => RequestId(self.last_request.fetch_add(1, Ordering::Relaxed) + 1),
                };
                debug!(request = %id, %device, ?kind, "the agent asks");
                // a question replaced ends as cancelled: its answer channel drops
                self.request = Some(Pending {
                    id,
                    device,
                    kind,
                    answer,
                    known: false,
                });
            }
            AgentEvent::Cancel => {
                debug!("BlueZ cancelled the agent's question");
                self.request = None;
            }
            AgentEvent::Release => {
                warn!("BlueZ released the pairing agent");
                self.request = None;
            }
        }
        self.refresh(ctx);
    }

    fn answer(&mut self, request: RequestId, answer: Answer, ctx: &mut Ctx<Self>) {
        let Some(pending) = self.request.take_if(|pending| pending.id == request) else {
            debug!(%request, "not the pending question, dropped an answer");
            return;
        };
        match pending.answer {
            Some(sender) => {
                if sender.send(answer).is_err() {
                    debug!(%request, "BlueZ stopped waiting for the answer");
                }
            }
            None if answer == Answer::Reject => {
                let remote = self.remote(pending.device);
                ctx.detach(async move {
                    if let Err(error) = remote.call(Interface::Device, "CancelPairing", &()).await {
                        warn!(error = error_chain(&error), "can't cancel the pairing");
                    }
                });
            }
            None => {}
        }
        self.refresh(ctx);
    }
}

/// A mirror that keeps only what the service shows of BlueZ's interfaces.
fn mirror(bus: &Bus) -> Mirror {
    let mut mirror = Mirror::new(bus);
    for interface in Interface::ALL {
        mirror.filter(interface.name(), interface.shown());
    }
    mirror
}

fn names() -> [&'static str; 3] {
    Interface::ALL.map(Interface::name)
}

fn root() -> ObjectPath<'static> {
    ObjectPath::from_static_str_unchecked(ROOT)
}

/// Lifts the soft block of the Bluetooth radios on a blocking thread. A failure is logged: turning
/// the adapter on then fails as blocked, which the state shows.
async fn unblock_radio(writer: OwnedFd) {
    match atria_core::spawn_blocking(move || rfkill::unblock(&writer)).await {
        Ok(Ok(())) => debug!("lifted the rfkill soft block"),
        Ok(Err(error)) => warn!(%error, "can't lift the rfkill soft block"),
        Err(error) => warn!(%error, "lifting the rfkill soft block failed"),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::path::Path;

    use atria_core::actor::Demand;
    use atria_core::definition::{Demanded, Service as _, check_generated};
    use atria_test_support::PrivateBus;
    use tempfile::TempDir;
    use tokio::sync::oneshot::error::TryRecvError;
    use zbus::Variant;

    use super::*;
    use crate::objects::READS;
    use crate::state::BluetoothFailureReason;

    const HCI0: &str = "/org/bluez/hci0";
    const PHONE: &str = "/org/bluez/hci0/dev_AA_00_00_00_00_01";
    const ADAPTER: &str = "00:1A:7D:DA:71:13";

    fn path(text: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(text).unwrap()
    }

    fn sessions_after(
        sessions: &mut HashMap<OwnedObjectPath, Session>,
        adapters: &[(&str, bool)],
        wanted: bool,
    ) -> Vec<(String, Step)> {
        let paths: Vec<_> = adapters
            .iter()
            .map(|&(name, powered)| (path(name), powered))
            .collect();
        discovery_steps(
            sessions,
            paths.iter().map(|(path, powered)| (path, *powered)),
            wanted,
        )
        .into_iter()
        .map(|(at, step)| {
            // as its call would leave the session
            if let Some(session) = sessions.get_mut(&at) {
                session.held = step == Step::Start;
            }
            (at.to_string(), step)
        })
        .collect()
    }

    const HCI1: &str = "/org/bluez/hci1";

    #[test]
    fn every_adapter_that_is_on_discovers_while_wanted() {
        let mut sessions = HashMap::new();
        let both = [(HCI0, true), (HCI1, false)];
        assert_eq!(sessions_after(&mut sessions, &both, false), []);
        assert_eq!(
            sessions_after(&mut sessions, &both, true),
            [(HCI0.into(), Step::Start)],
            "an adapter that's off doesn't"
        );
        assert_eq!(
            sessions_after(&mut sessions, &both, true),
            [],
            "nothing is started twice"
        );
        assert_eq!(
            sessions_after(&mut sessions, &[(HCI0, true), (HCI1, true)], true),
            [(HCI1.into(), Step::Start)],
            "an adapter that's turned on discovers too"
        );
    }

    #[test]
    fn discovery_stops_when_it_is_no_longer_wanted() {
        let mut sessions = HashMap::new();
        let both = [(HCI0, true), (HCI1, true)];
        sessions_after(&mut sessions, &both, true);
        assert_eq!(
            sessions_after(&mut sessions, &both, false),
            [(HCI0.into(), Step::Stop), (HCI1.into(), Step::Stop)]
        );
        assert_eq!(sessions_after(&mut sessions, &both, false), []);
    }

    #[test]
    fn an_adapter_turned_off_loses_its_session_and_discovers_again_when_turned_on() {
        let mut sessions = HashMap::new();
        sessions_after(&mut sessions, &[(HCI0, true)], true);
        assert_eq!(sessions_after(&mut sessions, &[(HCI0, false)], true), []);
        assert!(!sessions[&path(HCI0)].held, "BlueZ ended it");
        assert_eq!(
            sessions_after(&mut sessions, &[(HCI0, true)], true),
            [(HCI0.into(), Step::Start)]
        );
    }

    #[test]
    fn the_session_of_an_adapter_that_went_is_dropped() {
        let mut sessions = HashMap::new();
        sessions_after(&mut sessions, &[(HCI0, true), (HCI1, true)], true);
        sessions_after(&mut sessions, &[(HCI1, true)], true);
        assert!(!sessions.contains_key(&path(HCI0)));
        assert_eq!(
            sessions_after(&mut sessions, &[(HCI0, true), (HCI1, true)], true),
            [(HCI0.into(), Step::Start)],
            "one that comes back starts afresh"
        );
    }

    #[test]
    fn a_failed_start_waits_to_be_asked_again() {
        let mut sessions = HashMap::new();
        sessions_after(&mut sessions, &[(HCI0, true)], true);
        let session = sessions.get_mut(&path(HCI0)).unwrap();
        session.held = false;
        session.failed = true;
        assert_eq!(sessions_after(&mut sessions, &[(HCI0, true)], true), []);
        sessions.get_mut(&path(HCI0)).unwrap().failed = false;
        assert_eq!(
            sessions_after(&mut sessions, &[(HCI0, true)], true),
            [(HCI0.into(), Step::Start)]
        );
    }

    #[test]
    fn a_session_with_a_call_running_waits_for_it() {
        let mut session = Session {
            busy: true,
            ..Session::default()
        };
        assert_eq!(session.settle(true, true), None);
        assert_eq!(session.settle(false, true), None);
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Bluetooth::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_test_session_points_rfkill_away_from_the_machine() {
        let named = Backends::from_environment(|name| {
            (name == RFKILL_VARIABLE).then(|| OsString::from("/s/rfkill"))
        });
        assert_eq!(named.rfkill, RfkillSource::Socket("/s/rfkill".into()));
        assert_eq!(
            Backends::from_environment(|_| None).rfkill,
            RfkillSource::Device(RFKILL.into())
        );
    }

    fn adapter_entries(powered: bool) -> Vec<(&'static str, Variant<'static>)> {
        vec![
            ("Address", Variant::from(ADAPTER.to_owned())),
            ("Name", Variant::from("laptop")),
            ("Alias", Variant::from("laptop")),
            ("Powered", Variant::from(powered)),
            ("Discovering", Variant::from(false)),
            ("Discoverable", Variant::from(false)),
            ("Pairable", Variant::from(true)),
        ]
    }

    fn device_entries(paired: bool) -> Vec<(&'static str, Variant<'static>)> {
        vec![
            ("Address", Variant::from("AA:00:00:00:00:01".to_owned())),
            (
                "Adapter",
                Variant::from(ObjectPath::try_from(HCI0).unwrap()),
            ),
            ("Alias", Variant::from("Phone")),
            ("Name", Variant::from("Phone")),
            ("Icon", Variant::from("phone")),
            ("Paired", Variant::from(paired)),
            ("Bonded", Variant::from(paired)),
            ("Trusted", Variant::from(false)),
            ("Connected", Variant::from(false)),
            ("Blocked", Variant::from(false)),
        ]
    }

    /// The actor on a bus without BlueZ, whose mirror is filled by hand: for handlers that make
    /// no call to BlueZ.
    async fn idle(bus: &PrivateBus, last_request: &Arc<AtomicU64>) -> Bluetooth {
        let bus = Bus::connect(&bus.address).await.unwrap();
        let (_events, agent_events) = mpsc::channel(AGENT_QUEUE);
        let owners = Owners::follow(&bus, &[Name::Exact(BLUEZ)]).await.unwrap();
        Bluetooth {
            bus,
            owners,
            mirror: Mirror::detached(),
            bluez: OwnedUniqueName::try_from(":1.99").unwrap(),
            followed: true,
            last_request: Arc::clone(last_request),
            agent_events,
            rfkill: None,
            discovery_calls: JoinSet::new(),
            operations: HashMap::new(),
            last_call: 0,
            sessions: HashMap::new(),
            request: None,
            discovery: false,
        }
    }

    fn fill(
        bluetooth: &mut Bluetooth,
        at: &str,
        interface: Interface,
        entries: Vec<(&str, Variant<'static>)>,
    ) {
        let owner = bluetooth.bluez.clone();
        bluetooth.mirror.fill(
            owner.inner(),
            &ObjectPath::try_from(at.to_owned()).unwrap(),
            interface.name(),
            entries,
        );
    }

    /// A laptop with an adapter that's on and a phone that isn't paired.
    async fn with_phone(bus: &PrivateBus) -> Bluetooth {
        let mut bluetooth = idle(bus, &Arc::default()).await;
        fill(
            &mut bluetooth,
            HCI0,
            Interface::Adapter,
            adapter_entries(true),
        );
        fill(
            &mut bluetooth,
            PHONE,
            Interface::Device,
            device_entries(false),
        );
        bluetooth
    }

    fn display(passkey: u32, entered: u16) -> AgentEvent {
        AgentEvent::Request {
            device: path(PHONE),
            kind: RequestKind::DisplayPasskey { passkey, entered },
            answer: None,
        }
    }

    fn asked(
        bluetooth: &mut Bluetooth,
        ctx: &mut Ctx<Bluetooth>,
        kind: RequestKind,
    ) -> oneshot::Receiver<Answer> {
        let (sender, answer) = oneshot::channel();
        bluetooth.agent_event(
            AgentEvent::Request {
                device: path(PHONE),
                kind,
                answer: Some(sender),
            },
            ctx,
        );
        answer
    }

    fn shown(ctx: &Ctx<Bluetooth>) -> Option<(RequestId, RequestKind)> {
        let request = ctx.published().request.as_ref()?;
        Some((request.id, request.kind.clone()))
    }

    #[tokio::test]
    async fn a_shown_passkey_is_one_question_that_ends_when_the_device_is_paired() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();

        bluetooth.agent_event(display(42, 0), &mut ctx);
        let (id, kind) = shown(&ctx).unwrap();
        assert_eq!(
            kind,
            RequestKind::DisplayPasskey {
                passkey: 42,
                entered: 0
            }
        );
        // it comes again with each key typed on the device
        bluetooth.agent_event(display(42, 3), &mut ctx);
        let (again, kind) = shown(&ctx).unwrap();
        assert_eq!(again, id);
        assert_eq!(
            kind,
            RequestKind::DisplayPasskey {
                passkey: 42,
                entered: 3
            }
        );

        // the mirror holds the first read of an object: it is read again as a new one
        bluetooth.mirror.forget(bluetooth.bluez.clone().inner());
        fill(
            &mut bluetooth,
            HCI0,
            Interface::Adapter,
            adapter_entries(true),
        );
        fill(
            &mut bluetooth,
            PHONE,
            Interface::Device,
            device_entries(true),
        );
        bluetooth.refresh(&mut ctx);
        assert_eq!(shown(&ctx), None);
        // the next one is a new question
        bluetooth.agent_event(display(42, 0), &mut ctx);
        assert_ne!(shown(&ctx).map(|(next, _)| next), Some(id));
    }

    #[tokio::test]
    async fn rejecting_a_shown_passkey_ends_the_question() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        bluetooth.agent_event(display(42, 0), &mut ctx);
        let (id, _) = shown(&ctx).unwrap();

        bluetooth.answer(id, Answer::Reject, &mut ctx);
        assert_eq!(shown(&ctx), None);
        // the call that cancels the pairing goes out: BlueZ isn't there, which is only logged
        Ctx::settle(&mut bluetooth, &mut ctx).await.unwrap();
    }

    #[tokio::test]
    async fn bluez_cancelling_a_question_ends_it_and_the_agent_answers_cancelled() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        let mut answer = asked(
            &mut bluetooth,
            &mut ctx,
            RequestKind::Confirm { passkey: 7 },
        );
        assert_eq!(answer.try_recv().err(), Some(TryRecvError::Empty));
        assert!(shown(&ctx).is_some());

        bluetooth.agent_event(AgentEvent::Cancel, &mut ctx);
        assert_eq!(shown(&ctx), None);
        // the sender is gone: the agent's method ends as cancelled
        assert_eq!(answer.try_recv().err(), Some(TryRecvError::Closed));

        let mut answer = asked(&mut bluetooth, &mut ctx, RequestKind::Authorize);
        bluetooth.agent_event(AgentEvent::Release, &mut ctx);
        assert_eq!(shown(&ctx), None);
        assert_eq!(answer.try_recv().err(), Some(TryRecvError::Closed));
    }

    #[tokio::test]
    async fn a_question_replaced_by_another_ends_the_first_as_cancelled() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        let mut first = asked(&mut bluetooth, &mut ctx, RequestKind::Authorize);
        let mut second = asked(
            &mut bluetooth,
            &mut ctx,
            RequestKind::Confirm { passkey: 1 },
        );
        assert_eq!(first.try_recv().err(), Some(TryRecvError::Closed));
        assert_eq!(second.try_recv().err(), Some(TryRecvError::Empty));
    }

    #[tokio::test]
    async fn a_question_before_its_device_is_known_waits_and_ends_with_the_device() {
        let bus = PrivateBus::start();
        let mut bluetooth = idle(&bus, &Arc::default()).await;
        fill(
            &mut bluetooth,
            HCI0,
            Interface::Adapter,
            adapter_entries(true),
        );
        let mut ctx = Ctx::detached();

        let mut answer = asked(&mut bluetooth, &mut ctx, RequestKind::Authorize);
        assert_eq!(shown(&ctx), None, "the device isn't announced yet");
        assert_eq!(
            answer.try_recv().err(),
            Some(TryRecvError::Empty),
            "but it waits"
        );

        fill(
            &mut bluetooth,
            PHONE,
            Interface::Device,
            device_entries(false),
        );
        bluetooth.refresh(&mut ctx);
        assert_eq!(
            shown(&ctx).map(|(_, kind)| kind),
            Some(RequestKind::Authorize)
        );

        // the device goes away: the question has nobody to ask about
        bluetooth.mirror.forget(bluetooth.bluez.clone().inner());
        fill(
            &mut bluetooth,
            HCI0,
            Interface::Adapter,
            adapter_entries(true),
        );
        bluetooth.refresh(&mut ctx);
        assert_eq!(shown(&ctx), None);
        assert_eq!(answer.try_recv().err(), Some(TryRecvError::Closed));
    }

    #[tokio::test]
    async fn an_answer_reaches_the_agent_only_for_the_pending_question() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        let mut answer = asked(
            &mut bluetooth,
            &mut ctx,
            RequestKind::Confirm { passkey: 7 },
        );
        let (id, _) = shown(&ctx).unwrap();

        bluetooth.answer(RequestId(id.0 + 1), Answer::Accept, &mut ctx);
        assert_eq!(answer.try_recv().err(), Some(TryRecvError::Empty));
        bluetooth.answer(id, Answer::Accept, &mut ctx);
        assert_eq!(answer.try_recv().ok(), Some(Answer::Accept));
        assert_eq!(shown(&ctx), None);
    }

    #[tokio::test]
    async fn a_code_bluez_would_refuse_leaves_the_question_open() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        let mut pin = asked(&mut bluetooth, &mut ctx, RequestKind::EnterPinCode);
        let (id, _) = shown(&ctx).unwrap();
        let typed = |code: &str| EnterPinCode {
            request_id: id.to_string(),
            pin_code: code.into(),
        };

        for refused in ["", "12345678901234567", "häj"] {
            bluetooth.enter_pin_code(typed(refused), &mut ctx);
            assert_eq!(
                pin.try_recv().err(),
                Some(TryRecvError::Empty),
                "{refused:?}"
            );
            assert_eq!(shown(&ctx).map(|(next, _)| next), Some(id), "{refused:?}");
        }
        bluetooth.enter_pin_code(typed("0000"), &mut ctx);
        assert_eq!(pin.try_recv().ok(), Some(Answer::PinCode("0000".into())));

        let mut passkey = asked(&mut bluetooth, &mut ctx, RequestKind::EnterPasskey);
        let (id, _) = shown(&ctx).unwrap();
        let typed = |digits: &str| EnterPasskey {
            request_id: id.to_string(),
            passkey: digits.into(),
        };
        for refused in ["", "1234567", "12a4", "-1"] {
            bluetooth.enter_passkey(typed(refused), &mut ctx);
            assert_eq!(
                passkey.try_recv().err(),
                Some(TryRecvError::Empty),
                "{refused:?}"
            );
        }
        bluetooth.enter_passkey(typed(" 012345 "), &mut ctx);
        assert_eq!(passkey.try_recv().ok(), Some(Answer::Passkey(12345)));
    }

    #[tokio::test]
    async fn a_run_keeps_counting_the_questions_where_the_last_left_off() {
        let bus = PrivateBus::start();
        let counter = Arc::new(AtomicU64::new(0));
        let ask_in_a_run = async || {
            let mut bluetooth = idle(&bus, &counter).await;
            fill(
                &mut bluetooth,
                HCI0,
                Interface::Adapter,
                adapter_entries(true),
            );
            fill(
                &mut bluetooth,
                PHONE,
                Interface::Device,
                device_entries(false),
            );
            let mut ctx = Ctx::detached();
            bluetooth.agent_event(display(1, 0), &mut ctx);
            shown(&ctx).unwrap().0
        };
        let first = ask_in_a_run().await;
        assert_ne!(ask_in_a_run().await, first);
    }

    #[tokio::test]
    async fn a_failed_discovery_start_is_not_held_and_a_later_one_is() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        let discovered = |start, result| {
            Ok(Discovered {
                adapter: path(HCI0),
                start,
                result,
            })
        };

        let failure = Failure::new(BluetoothFailureReason::NotAllowed, "NotReady");
        bluetooth.discovery_done(discovered(true, Err(failure)), &mut ctx);
        assert!(bluetooth.sessions[&path(HCI0)].failed);
        assert!(!bluetooth.sessions[&path(HCI0)].held);

        // asked anew, and it works
        bluetooth.discovery_done(discovered(true, Ok(())), &mut ctx);
        assert!(bluetooth.sessions[&path(HCI0)].held);
    }

    #[tokio::test]
    async fn a_turn_of_the_run_reads_the_mirror_once() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        let reads = || READS.with(std::cell::Cell::get);

        let before = reads();
        bluetooth
            .mirror_changed(Ok(Changes::default()), &mut ctx)
            .unwrap();
        assert_eq!(reads() - before, 1, "a change of the mirror");
        let before = reads();
        bluetooth.agent_event(display(42, 0), &mut ctx);
        assert_eq!(reads() - before, 1, "a question of the agent");
    }

    #[tokio::test]
    async fn a_state_is_published_only_while_the_objects_are_followed() {
        let bus = PrivateBus::start();
        let mut bluetooth = with_phone(&bus).await;
        let mut ctx = Ctx::detached();
        bluetooth.unfollow_objects(&mut ctx);
        bluetooth.refresh(&mut ctx);
        assert_eq!(
            *ctx.published(),
            BluetoothState::default(),
            "nothing to make it of"
        );
        fill(
            &mut bluetooth,
            HCI0,
            Interface::Adapter,
            adapter_entries(true),
        );
        fill(
            &mut bluetooth,
            PHONE,
            Interface::Device,
            device_entries(false),
        );
        bluetooth.followed = true;
        bluetooth.refresh(&mut ctx);
        assert_eq!(ctx.published().devices.len(), 1);
    }

    fn rfkill_socket(dir: &TempDir) -> (UnixListener, RfkillDevice) {
        let socket = dir.path().join("rfkill");
        let listener = UnixListener::bind(&socket).unwrap();
        let device = RfkillDevice::open(&RfkillSource::Socket(socket)).unwrap();
        (listener, device)
    }

    #[tokio::test]
    async fn work_follows_the_needs_and_nothing_at_rest() {
        let bus = PrivateBus::start();
        let mut bluetooth = idle(&bus, &Arc::default()).await;
        let dir = TempDir::new().unwrap();
        let (_kernel, device) = rfkill_socket(&dir);
        let owner = format!("{:?}", bluetooth.bluez);
        let demand = |reads: &[atria_core::definition::PropertyId], discovery, agent| {
            let mut demand = Needs::<Bluetooth>::default();
            for &property in reads {
                demand = demand.read(property);
            }
            if discovery {
                demand = demand.place(BluetoothDiscovery);
            }
            if agent {
                demand = demand.place(BluetoothPairingAgent);
            }
            demand
        };
        let always = ["owners", "mirror", "agent-questions", "discovery-calls"];
        let objects = "objects[()](held, ())".to_owned();
        let agent = format!("agent[{owner}](held, ())");
        let cases = [
            (demand(&[], false, false), vec![]),
            (
                demand(&[BluetoothView::ADAPTERS], false, false),
                vec![objects.clone()],
            ),
            (
                demand(&[BluetoothView::ADAPTER], false, false),
                vec![objects.clone()],
            ),
            (
                demand(&[BluetoothView::DEVICES], false, false),
                vec![objects.clone()],
            ),
            (
                demand(&[BluetoothView::DISCOVERING], false, false),
                vec![objects.clone()],
            ),
            (
                demand(&[], true, false),
                vec![objects.clone(), "discovery[()](held, ())".to_owned()],
            ),
            (
                demand(&[], false, true),
                vec![objects.clone(), agent.clone()],
            ),
            // rfkill is read from the device, not from BlueZ's objects
            (demand(&[BluetoothView::RFKILL], false, false), vec![]),
        ];
        for (demand, extra) in cases {
            let mut expected: Vec<String> = always.map(str::to_owned).to_vec();
            expected.extend(extra);
            assert_eq!(bluetooth.work(&demand).described(), expected);
        }

        // with a device to read, a window that reads the block follows it
        bluetooth.rfkill = Some(device);
        let mut expected: Vec<String> = always.map(str::to_owned).to_vec();
        expected.push("rfkill".to_owned());
        assert_eq!(
            bluetooth
                .work(&demand(&[BluetoothView::RFKILL], false, false))
                .described(),
            expected
        );
        assert_eq!(
            bluetooth.work(&demand(&[], false, false)).described(),
            always
        );
    }

    #[test]
    fn what_the_windows_read_and_place_is_the_services_demand() {
        let definition = Bluetooth::definition();
        let mut demanded = Demanded::default();
        demanded.read(BluetoothView::DEVICES);
        demanded.call("Bluetooth", "activity-bluetooth-discovery", Vec::new(), 1.0);
        demanded.call(
            "Bluetooth",
            "activity-bluetooth-pairing-agent",
            Vec::new(),
            1.0,
        );
        let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
        assert!(demand.reads(BluetoothView::DEVICES));
        assert!(!demand.reads(BluetoothView::ADAPTERS));
        assert!(demand.placed::<BluetoothDiscovery>().is_some());
        assert!(demand.placed::<BluetoothPairingAgent>().is_some());
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default()
        );
    }
}
