//! The [`Network`] service, an actor: it follows NetworkManager's name and its objects through
//! the property mirror, which applies the values a signal carries as they come, reads the saved
//! connections again on the settings signals, and publishes the state made of what it holds. What
//! costs work (the access points and their scans, the traffic samples, the secret agent) is
//! declared by [`work_for`](atria_core::actor::Actor::work_for) from what the windows read, ask
//! and place.
//!
//! **What holds the actor up:** the user's actions go to NetworkManager on calls of their own,
//! ordered per target ([`Ctx::detach_in`], and [`Ctx::spawn_in`] for a join, whose answer comes
//! back), and so do scans and the end of a join, so none of them waits for NetworkManager's
//! answer. The start, NetworkManager's restart, the reads that follow a change of what is
//! followed (the mirror's, the access points') and the agent's registration run on the actor,
//! each call bounded by the 5 s timeout: actions and signals wait for them meanwhile.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use atria_core::actor::{Attempt, Ctx, DemandOf, Done, Failure, Work};
use atria_core::definition::service;
use atria_core::{Secret, error_chain};
use atria_dbus::{
    Bus, Changes, Mirror, Name, Owners, absent, answered, broken, error_name, wait_any,
};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tracing::{debug, warn};
use zbus::names::OwnedUniqueName;
use zbus::{Connection, Variant};
use zbus::{ObjectPath, OwnedObjectPath};

use crate::Error;
use crate::agent::{self, Call, Refusal, Requests};
use crate::dbus::{self, MANAGER, NM, NM_PATH, NONE, NewSettings};
use crate::objects::{self, Object, Path};
use crate::scan::Scans;
use crate::state::{
    ActiveState, ConnectionUuid, InterfaceName, NetworkFailureReason, NetworkState, Security,
};
use crate::store::Store;
use crate::traffic::{self, Meter};
use crate::view::{
    AnswerSecretRequest, CancelSecretRequest, ConnectAccessPoint, DisconnectDevice, Forget,
    NetworkSecretAgent, NetworkTraffic, NetworkView, Rescan, SetActive, SetAutoconnect,
    SetNetworkingEnabled, SetWirelessEnabled, Traffic, rate, request_number,
};

const NET_DEV: &str = "/proc/net/dev";
const NAMES: [Name; 1] = [Name::Exact(NM)];

/// Where the service finds its backends. Each is explicit, so that a test can't reach the real
/// ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the bus NetworkManager is on, the system bus.
    pub system_bus: String,
    /// The kernel's traffic counters, `/proc/net/dev`.
    pub traffic: PathBuf,
}

impl Backends {
    /// The machine's own: the system bus at `$DBUS_SYSTEM_BUS_ADDRESS` or, where that's unset, the
    /// standard address, and `/proc/net/dev`.
    pub fn system() -> Self {
        Self {
            system_bus: atria_dbus::system_bus_address(),
            traffic: PathBuf::from(NET_DEV),
        }
    }
}

/// What the service keeps across its runs: its backends, and the number of the last request for
/// secrets, so that ids don't repeat. A clone shares that number, so the runs a clone starts
/// don't repeat ids either.
#[derive(Debug, Clone)]
pub struct NetworkConfig {
    backends: Backends,
    last_request: Arc<AtomicU64>,
}

impl NetworkConfig {
    /// The config for `backends`, usually [`Backends::system`].
    #[must_use]
    pub fn new(backends: Backends) -> Self {
        Self {
            backends,
            last_request: Arc::new(AtomicU64::new(0)),
        }
    }
}

/// What a call to NetworkManager is about: calls for one target run in order, and a newer one
/// replaces one that waits, so a target ends at the last value asked; calls for different
/// targets run at once.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Lane {
    /// Wi-Fi's switch.
    WirelessEnabled,
    /// The switch of all networking.
    NetworkingEnabled,
    /// A connection.
    Connection(ConnectionUuid),
    /// A device.
    Device(InterfaceName),
}

/// The network service. A run connects to the system bus, follows NetworkManager's name, tracks
/// the objects the state is made of in the property mirror, reads the saved connections, and
/// publishes the state. Fails with:
///
/// - [`Error::NotRunning`] when NetworkManager isn't on the bus, and [`Error::Left`] when it
///   leaves: [`Recovery::Unavailable`](atria_core::Recovery), until its name has an owner
///   again;
/// - every other error, such as a bus that can't be reached or closes the connection:
///   [`Recovery::Retry`](atria_core::Recovery).
pub struct Network {
    bus: Bus,
    owners: Owners,
    mirror: Mirror,
    /// The unique name of the process that owns NetworkManager's name.
    owner: OwnedUniqueName,
    /// What the mirror and the saved connections' reads hold, parsed.
    store: Store,
    /// Saved connections a signal named since they were last read.
    dirty: BTreeSet<Object>,
    meter: Meter,
    /// The devices a traffic ask named that the manager doesn't list, logged once while asked.
    unlisted: BTreeSet<InterfaceName>,
    scans: Scans,
    /// The requests for secrets that wait for the user.
    requests: Requests,
    /// NetworkManager's unique name, which the agent's object lets in; kept in step with `owner`.
    networkmanager: Arc<StdMutex<OwnedUniqueName>>,
    /// The calls NetworkManager makes to the agent.
    agent_calls: mpsc::Receiver<Call>,
    /// New networks whose profile lives in NetworkManager's memory until their activation ends.
    /// Lost with the run: the profile then stays in memory.
    joins: Joins,
    /// The activations an attempt follows until they are up or down, by active connection.
    activations: HashMap<Path, Followed>,
}

/// An activation followed until it ends, and the attempt waiting for it.
#[derive(Debug)]
struct Followed {
    /// The call's attempt; `None` for one NetworkManager started on its own that nobody watches.
    pending: Option<Attempt<NetworkFailureReason>>,
    /// Whether the call wants the connection up.
    up: bool,
    /// Whether the active connection has been read since.
    seen: bool,
}

impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Network")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

/// The joins of new networks that wait for their activation to end, and the ones that ended
/// since the last publish.
#[derive(Debug, Default)]
struct Joins {
    pending: Vec<Join>,
    ended: Vec<(Path, Ending)>,
}

impl Joins {
    /// Follows a join that came back, checked against the store at once: its activation may
    /// have been read, or even ended, before the answer came.
    fn push(
        &mut self,
        store: &mut Store,
        profile: Path,
        active: Path,
        pending: Attempt<NetworkFailureReason>,
    ) {
        self.pending.push(Join {
            profile,
            active,
            seen: false,
            pending: Some(pending),
        });
        self.watch(store);
    }

    /// Checks every join against `store`, as an apply leaves it: one batch can bring an
    /// activation's end and the manager's list without it, which the store drops at its next
    /// retain. An ended join's profile is saved if it came up and deleted otherwise, at the next
    /// publish; the pending ones' profiles don't count as saved meanwhile.
    fn watch(&mut self, store: &mut Store) {
        let ended = &mut self.ended;
        self.pending.retain_mut(|join| {
            let ending = join.ending(store.active_state(&join.active));
            if let Some(ending) = ending {
                ended.push((join.profile.clone(), ending));
                if let Some(pending) = join.pending.take() {
                    match ending {
                        Ending::Save => pending.done(),
                        Ending::Delete => {
                            pending.fail(activation_failed(store.failure_of(&join.active)));
                        }
                    }
                }
            }
            ending.is_none()
        });
        store.unsaved = self
            .pending
            .iter()
            .map(|join| join.profile.clone())
            .collect();
    }
}

/// A join of a new network, followed until its activation ends.
#[derive(Debug)]
struct Join {
    profile: Path,
    active: Path,
    /// Whether the active connection has been read since the join.
    seen: bool,
    /// The call's attempt, which ends with the activation.
    pending: Option<Attempt<NetworkFailureReason>>,
}

/// What a join's call brings back: the profile it added and the activation, for the owner of
/// NetworkManager's name it was sent to.
#[derive(Debug)]
struct Joined {
    owner: OwnedUniqueName,
    profile: Path,
    active: Path,
    pending: Attempt<NetworkFailureReason>,
}

/// Why a join didn't get as far as an activation, with the call's attempt to fail.
struct JoinFailed {
    pending: Attempt<NetworkFailureReason>,
    failure: Failure<NetworkFailureReason>,
}

/// What the end of an activation does to the profile it started from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Save,
    Delete,
}

impl Join {
    /// What `state` of the active connection means for the profile: `None` while the activation
    /// goes on. An active connection that isn't read yet is no end before it has been read once,
    /// since the manager lists it a moment after the join is answered.
    fn ending(&mut self, state: Option<ActiveState>) -> Option<Ending> {
        match state {
            Some(ActiveState::Activated) => Some(Ending::Save),
            Some(ActiveState::Deactivated) => Some(Ending::Delete),
            Some(_) => {
                self.seen = true;
                None
            }
            None => self.seen.then_some(Ending::Delete),
        }
    }
}

#[service(
    state = NetworkState,
    view = NetworkView,
    failure = NetworkFailureReason,
    queries(Traffic),
    activities(NetworkSecretAgent),
    lane = Lane
)]
impl Network {
    async fn start(config: &NetworkConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let bus = Bus::connect(&config.backends.system_bus)
            .await
            .map_err(Error::Bus)?;
        let owners = Owners::follow(&bus, &NAMES).await.map_err(Error::Bus)?;
        let owner = owners.owner(NM).cloned().ok_or(Error::NotRunning)?;
        let networkmanager = Arc::new(StdMutex::new(owner.clone()));
        let (server, agent_calls) = agent::server(Arc::clone(&networkmanager));
        bus.connection()
            .object_server()
            .at(agent::PATH, server)
            .await
            .map_err(|source| Error::Bus(atria_dbus::Error::Subscribe(Box::new(source))))?;
        let mut network = Self {
            mirror: Mirror::new(&bus),
            bus,
            owners,
            owner,
            store: Store::default(),
            dirty: BTreeSet::new(),
            meter: Meter::new(config.backends.traffic.clone()),
            unlisted: BTreeSet::new(),
            scans: Scans::default(),
            requests: Requests::new(Arc::clone(&config.last_request)),
            networkmanager,
            agent_calls,
            joins: Joins::default(),
            activations: HashMap::new(),
        };
        network.read(Self::reads_access_points(ctx)).await?;
        network.publish(ctx);
        Ok(network)
    }

    /// The owners of NetworkManager's name, the mirror and the agent's calls, always; the scan
    /// when one is due; the access points while a window reads them; one sampling of the
    /// counters for every device asked; and the agent while one is placed, keyed by
    /// NetworkManager's owner, since a new one doesn't know it.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.stream("owners", |network| &mut network.owners, Self::owner_moved)
            .stream(
                "mirror",
                |network| &mut network.mirror,
                Self::mirror_changed,
            )
            .stream(
                "agent",
                |network| &mut network.agent_calls,
                Self::agent_call,
            )
            .at("scan", self.scans.next(), Self::scan);
        if demand.reads(NetworkView::ACCESS_POINTS) {
            work.held(
                "access-points",
                Self::follow_access_points,
                Self::drop_access_points,
            );
        }
        let devices: BTreeSet<InterfaceName> = demand
            .queries::<Traffic>()
            .map(|traffic| InterfaceName(traffic.device_id.clone()))
            .collect();
        if !devices.is_empty() {
            // one item for every device: one read of the counters serves them all
            work.every_with("traffic", (), traffic::PERIOD, devices, Self::sample)
                .on_stop(Self::stop_sampling);
        }
        if demand.placed::<NetworkSecretAgent>().is_some() {
            work.held_with(
                "agent",
                self.owner.clone(),
                (),
                Self::register,
                Self::unregister,
            );
        }
        work
    }

    async fn wait_for_backend(config: &NetworkConfig, _cause: &Error) -> Result<(), Error> {
        wait_any(&config.backends.system_bus, &NAMES)
            .await
            .map_err(Error::Bus)
    }

    #[action]
    fn set_networking_enabled(
        &mut self,
        SetNetworkingEnabled { enabled }: SetNetworkingEnabled,
        ctx: &mut Ctx<Self>,
    ) {
        debug!(enabled, "setting networking");
        let connection = self.connection().clone();
        ctx.detach_in(Lane::NetworkingEnabled, async move {
            refused("switching networking", dbus::enable(&connection, enabled)).await;
        });
    }

    #[action]
    fn set_wireless_enabled(
        &mut self,
        SetWirelessEnabled { enabled }: SetWirelessEnabled,
        ctx: &mut Ctx<Self>,
    ) {
        debug!(enabled, "setting Wi-Fi");
        let connection = self.connection().clone();
        ctx.detach_in(Lane::WirelessEnabled, async move {
            let value = Variant::from(enabled);
            let manager = ObjectPath::from_static_str_unchecked(NM_PATH);
            let set = dbus::set_property(&connection, &manager, MANAGER, "WirelessEnabled", &value);
            refused("switching Wi-Fi", set).await;
        });
    }

    /// A join, on a call of its own: the access points the store doesn't hold yet (nothing
    /// reads them) are read by the call, so the mirror follows nothing it would have to drop
    /// again. The password never reaches a log line. Its attempt ends with the activation.
    #[action]
    fn connect_access_point(
        &mut self,
        connect: ConnectAccessPoint,
        ctx: &mut Ctx<Self>,
    ) -> Done<NetworkFailureReason> {
        let ConnectAccessPoint {
            device_id,
            ssid,
            security,
            password,
        } = connect;
        let device = InterfaceName(device_id);
        let Some(device_path) = self.store.wifi_device(&device).cloned() else {
            return Err(Failure::new(
                NetworkFailureReason::NotFound,
                "no such Wi-Fi device",
            ));
        };
        let connection = self.connection().clone();
        let pending = ctx.attempt();
        if let Some(saved) = self.store.saved_wifi(&ssid, security).cloned() {
            debug!(%device, ssid, "activating the saved connection");
            ctx.spawn_in(
                Lane::Device(device),
                async move {
                    dbus::activate_connection(&connection, &saved, &device_path, &NONE).await
                },
                move |this: &mut Self,
                      taken: zbus::Result<OwnedObjectPath>,
                      ctx: &mut Ctx<Self>| {
                    this.follow(taken, Some(pending), true, ctx);
                },
            );
            return Ok(());
        }
        let candidates: Vec<(Path, Option<objects::AccessPoint>)> = self
            .store
            .access_point_paths(&device_path)
            .iter()
            .map(|path| (path.clone(), self.store.access_point(path).cloned()))
            .collect();
        let join = NewJoin {
            owner: self.owner.clone(),
            device: device.clone(),
            device_path,
            ssid,
            security,
            password: ConnectAccessPoint::typed(password),
            pending,
        };
        ctx.spawn_in(
            Lane::Device(device),
            async move { join_new(&connection, join, candidates).await },
            Self::joined,
        );
        Ok(())
    }

    /// Starts or takes down a saved connection. Its attempt ends when the connection is up or
    /// gone, which follows the active connection's state as the mirror reports it.
    #[action]
    fn set_active(
        &mut self,
        SetActive {
            saved_connection_id,
            active,
        }: SetActive,
        ctx: &mut Ctx<Self>,
    ) -> Done<NetworkFailureReason> {
        let uuid = ConnectionUuid(saved_connection_id);
        if active {
            self.bring_up(uuid, ctx)
        } else {
            self.take_down(uuid, ctx);
            Ok(())
        }
    }

    #[action]
    fn set_autoconnect(
        &mut self,
        SetAutoconnect {
            saved_connection_id,
            autoconnect,
        }: SetAutoconnect,
        ctx: &mut Ctx<Self>,
    ) {
        let uuid = ConnectionUuid(saved_connection_id);
        let Some(path) = self.store.saved_path(&uuid).cloned() else {
            debug!(%uuid, "no such saved connection, dropped an autoconnect");
            return;
        };
        let connection = self.connection().clone();
        ctx.detach_in(Lane::Connection(uuid), async move {
            let changed = async {
                let mut settings = dbus::get_settings(&connection, &path).await?;
                let general = settings.entry("connection".to_owned()).or_default();
                // a missing key is NetworkManager's default, on
                let current = general
                    .get("autoconnect")
                    .and_then(|value| bool::try_from(value).ok())
                    .unwrap_or(true);
                if current == autoconnect {
                    return Ok(());
                }
                general.insert(
                    "autoconnect".to_owned(),
                    Variant::from(autoconnect).try_into()?,
                );
                dbus::update2(&connection, &path, &settings, 0, &HashMap::new()).await?;
                Ok(())
            };
            refused("changing a connection's autoconnect", changed).await;
        });
    }

    #[action]
    fn disconnect_device(
        &mut self,
        DisconnectDevice { device_id }: DisconnectDevice,
        ctx: &mut Ctx<Self>,
    ) {
        let interface = InterfaceName(device_id);
        let Some(path) = self.store.device_path(&interface).cloned() else {
            warn!(%interface, "no such device, dropped a disconnect");
            return;
        };
        debug!(%interface, "disconnecting");
        let connection = self.connection().clone();
        ctx.detach_in(Lane::Device(interface), async move {
            refused(
                "disconnecting a device",
                dbus::disconnect(&connection, &path),
            )
            .await;
        });
    }

    #[action]
    fn forget(
        &mut self,
        Forget {
            saved_connection_id,
        }: Forget,
        ctx: &mut Ctx<Self>,
    ) {
        let uuid = ConnectionUuid(saved_connection_id);
        let Some(path) = self.store.saved_path(&uuid).cloned() else {
            warn!(%uuid, "no such saved connection, nothing to forget");
            return;
        };
        debug!(%uuid, "forgetting");
        let connection = self.connection().clone();
        ctx.detach_in(Lane::Connection(uuid), async move {
            refused("forgetting a connection", dbus::delete(&connection, &path)).await;
        });
    }

    /// A scan as soon as the gap since the last one allows: the scan timer follows.
    #[action]
    fn rescan(&mut self, _: Rescan) {
        self.scans.request(Instant::now());
    }

    #[action]
    fn answer_secret_request(&mut self, answer: AnswerSecretRequest, ctx: &mut Ctx<Self>) {
        let AnswerSecretRequest {
            secret_request_id,
            values,
        } = answer;
        let request = request_number(&secret_request_id);
        if self.requests.answer(request, values) {
            debug!(request, "answered a request for secrets");
        } else {
            debug!(request, "dropped an answer that fits no request");
        }
        self.publish(ctx);
    }

    #[action]
    fn cancel_secret_request(
        &mut self,
        CancelSecretRequest { secret_request_id }: CancelSecretRequest,
        ctx: &mut Ctx<Self>,
    ) {
        let request = request_number(&secret_request_id);
        if self.requests.end(request, Refusal::UserCanceled) {
            debug!(request, "the user cancelled a request for secrets");
        }
        self.publish(ctx);
    }
}

impl Network {
    fn connection(&self) -> &Connection {
        self.bus.connection()
    }

    /// Publishes the state, after the calls that end the joins that ended went out.
    fn publish(&mut self, ctx: &mut Ctx<Self>) {
        self.settle_activations(ctx);
        for (profile, ending) in std::mem::take(&mut self.joins.ended) {
            debug!(?ending, "a join ended");
            let connection = self.connection().clone();
            ctx.detach(async move {
                let ended = async {
                    match ending {
                        Ending::Save => dbus::save(&connection, &profile).await,
                        Ending::Delete => dbus::delete(&connection, &profile).await,
                    }
                };
                refused("ending a join", ended).await;
            });
        }
        let mut state = self.store.snapshot(Self::reads_access_points(ctx));
        state.secret_requests = self.requests.published();
        ctx.publish(state);
    }

    /// Whether a counting window reads the access points, which are then followed and scanned for.
    fn reads_access_points(ctx: &Ctx<Self>) -> bool {
        ctx.demand().reads(NetworkView::ACCESS_POINTS)
    }

    /// Reads what the state is made of, the access points too when `access_points`, and fails
    /// when NetworkManager's manager object can't be read, since there is no state without it.
    async fn read(&mut self, access_points: bool) -> Result<(), Error> {
        self.sync(access_points).await?;
        if self.store.has_manager() {
            Ok(())
        } else {
            Err(Error::Unreadable)
        }
    }

    async fn owner_moved(
        &mut self,
        moved: Result<BTreeSet<String>, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        moved.map_err(Error::Bus)?;
        let Some(owner) = self.owners.owner(NM).cloned() else {
            return Err(Error::Left);
        };
        if owner != self.owner {
            self.restart(owner, Self::reads_access_points(ctx)).await?;
            self.publish(ctx);
        }
        Ok(())
    }

    /// Follows a new owner of NetworkManager's name: what the old one said is dropped, and so is
    /// what its calls bring back. The agent is keyed by the owner, so the work registers it with
    /// the new one.
    async fn restart(&mut self, owner: OwnedUniqueName, access_points: bool) -> Result<(), Error> {
        let old = std::mem::replace(&mut self.owner, owner);
        *self
            .networkmanager
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = self.owner.clone();
        self.mirror.forget(old.inner());
        self.store = Store::default();
        self.dirty.clear();
        self.joins = Joins::default();
        for followed in std::mem::take(&mut self.activations).into_values() {
            if let Some(pending) = followed.pending {
                pending.fail(Failure::new(
                    NetworkFailureReason::Unavailable,
                    "NetworkManager restarted",
                ));
            }
        }
        // what the old one asked is moot
        self.requests.end_all(Refusal::AgentCanceled);
        self.read(access_points).await
    }

    async fn mirror_changed(
        &mut self,
        changes: Result<Changes, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.apply(&changes.map_err(Error::Bus)?);
        self.sync(Self::reads_access_points(ctx)).await?;
        self.publish(ctx);
        Ok(())
    }

    /// Follows what's wanted in the mirror, reads the saved connections, and repeats until what's
    /// read leads to nothing new; what nothing wants any more is dropped.
    ///
    /// An object that can't be read (NetworkManager answers that it's gone, or not in time) is
    /// left out until a signal names it or what refers to it again.
    async fn sync(&mut self, access_points: bool) -> Result<(), Error> {
        let mut failed = BTreeSet::new();
        let mut followed = None;
        loop {
            let wanted = self.store.wanted(access_points);
            let grew = followed.as_ref() != Some(&wanted);
            if grew {
                self.mirror
                    .retain(
                        self.owner.inner(),
                        wanted.iter().filter_map(Object::followed),
                    )
                    .await
                    .map_err(Error::Bus)?;
                self.store.retain(&wanted);
                followed = Some(wanted.clone());
            }
            let read = self.read_saved(&wanted, &mut failed).await?;
            let changes = self.mirror.settle().await.map_err(Error::Bus)?;
            let moved = self.apply(&changes);
            if !(grew || read || moved) {
                return Ok(());
            }
        }
    }

    /// Takes the changes the mirror reports into the store: its objects are parsed again, and the
    /// signals that name a saved connection mark it to be read. The joins are checked against
    /// the store as it leaves it, before anything is dropped from it. Whether anything came of
    /// it.
    fn apply(&mut self, changes: &Changes) -> bool {
        let mut moved = false;
        for key in &changes.objects {
            if let Some(object) = Object::from_key(key) {
                match objects::mirrored(&self.mirror, self.owner.inner(), &object) {
                    Some(read) => self.store.insert(object, read),
                    None => self.store.remove(&object),
                }
                moved = true;
            }
        }
        for message in &changes.signals {
            if let Some(object) = objects::saved_changed(message) {
                self.dirty.insert(object);
                moved = true;
            }
        }
        self.joins.watch(&mut self.store);
        moved
    }

    /// Reads the wanted saved connections' list and settings that are dirty or haven't been read,
    /// and whether there were any.
    async fn read_saved(
        &mut self,
        wanted: &BTreeSet<Object>,
        failed: &mut BTreeSet<Object>,
    ) -> Result<bool, Error> {
        let dirty = std::mem::take(&mut self.dirty);
        let due: Vec<Object> = wanted
            .iter()
            .filter(|object| matches!(object, Object::Settings | Object::Connection(_)))
            .filter(|object| {
                !failed.contains(*object)
                    && (dirty.contains(*object) || !self.store.contains(object))
            })
            .cloned()
            .collect();
        if due.is_empty() {
            return Ok(false);
        }
        let mut reads = JoinSet::new();
        for object in due {
            let connection = self.connection().clone();
            reads.spawn(async move {
                let read = objects::read_saved(&connection, &object).await;
                (object, read)
            });
        }
        while let Some(joined) = reads.join_next().await {
            let (object, read) =
                joined.map_err(|error| Error::Bus(atria_dbus::Error::Read(Box::new(error))))?;
            match read {
                Ok(Some(read)) => self.store.insert(object, read),
                Ok(None) => {}
                Err(error) if absent(&error) => return Err(Error::Left),
                Err(error) if broken(&error) => {
                    return Err(Error::Bus(atria_dbus::Error::Read(Box::new(error))));
                }
                Err(error) => {
                    debug!(?object, error = error_chain(&error), "can't read, left out");
                    self.store.remove(&object);
                    failed.insert(object);
                }
            }
        }
        Ok(true)
    }

    /// While a window shows Wi-Fi networks: the access points are followed, and scanned for.
    async fn follow_access_points(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.scans.set_demanded(true, Instant::now());
        self.sync(true).await?;
        self.publish(ctx);
        Ok(())
    }

    /// No window shows them, or the run ends: what the store held of them goes with the sync.
    async fn drop_access_points(&mut self, ctx: &mut Ctx<Self>) {
        self.scans.set_demanded(false, Instant::now());
        // a bus that broke meanwhile ends the run through the mirror
        if let Err(error) = self.sync(false).await {
            debug!(error = error_chain(&error), "dropping the access points");
        }
        self.publish(ctx);
    }

    /// Asks every Wi-Fi device to scan, each on a call of its own. A refusal, such as during a
    /// scan or with Wi-Fi off, is logged at debug level: scans are best effort.
    fn scan(&mut self, ctx: &mut Ctx<Self>) {
        self.scans.scanned(Instant::now());
        for device in self.store.wifi_devices() {
            let connection = self.connection().clone();
            let device = device.clone();
            ctx.detach(async move {
                match dbus::request_scan(&connection, &device, &HashMap::new()).await {
                    Ok(()) => debug!(device = %device.as_str(), "scanning"),
                    Err(error) => debug!(error = error_chain(&error), "a scan request was refused"),
                }
            });
        }
    }

    /// Samples the counters once for every device asked, and answers each the state shows: a
    /// device the manager doesn't list fails its query `not-found`, and loopback stays unanswered.
    fn sample(&mut self, devices: &BTreeSet<InterfaceName>, ctx: &mut Ctx<Self>) {
        self.meter.sample();
        for rates in self.store.traffic(self.meter.rates()) {
            if !devices.contains(&rates.interface) {
                continue;
            }
            ctx.answer(
                &Traffic {
                    device_id: rates.interface.0,
                },
                NetworkTraffic {
                    known: true,
                    rx_bytes_per_second: rate(rates.rx_bytes_per_second),
                    tx_bytes_per_second: rate(rates.tx_bytes_per_second),
                },
            );
        }
        if self.store.has_manager() {
            for device in devices
                .iter()
                .filter(|device| !self.store.lists_device(device))
            {
                if self.unlisted.insert(device.clone()) {
                    warn!(device = %device.0, "traffic asked for a device NetworkManager doesn't list");
                }
            }
        }
    }

    /// Nothing asks for traffic any more: the next ask starts from a sample of its own.
    fn stop_sampling(&mut self, _ctx: &mut Ctx<Self>) {
        self.meter.reset();
        self.unlisted.clear();
    }

    /// Registers the agent with the owner of NetworkManager's name. A refusal is logged once: the
    /// run doesn't try again until NetworkManager restarts or the agent is placed again.
    async fn register(&mut self, _owner: &OwnedUniqueName, _ctx: &mut Ctx<Self>) {
        match dbus::register_with_capabilities(self.connection(), agent::IDENTIFIER, 0).await {
            Ok(()) => debug!("secret agent registered"),
            Err(error) => warn!(
                error = error_chain(&error),
                "NetworkManager refused the secret agent's registration"
            ),
        }
    }

    /// Takes the agent back, so NetworkManager stops asking it; the requests that wait then have
    /// no one to ask. An owner that left never knew it.
    async fn unregister(&mut self, owner: &OwnedUniqueName, ctx: &mut Ctx<Self>) {
        self.requests.end_all(Refusal::NoSecrets);
        self.publish(ctx);
        if *owner != self.owner {
            return;
        }
        if let Err(error) = dbus::unregister(self.connection()).await {
            warn!(
                error = error_chain(&error),
                "NetworkManager refused to take the agent back"
            );
        }
    }

    /// A call from NetworkManager to the agent.
    fn agent_call(&mut self, call: Call, ctx: &mut Ctx<Self>) {
        match call {
            Call::Get { asked, answer } => {
                // registered while placed: once it isn't, the agent's stop takes it back
                if ctx.demand().placed::<NetworkSecretAgent>().is_some() {
                    self.requests.ask(asked, answer);
                } else {
                    // the registration is on its way out
                    answer.send(Err(Refusal::NoSecrets)).unwrap_or_default();
                }
            }
            Call::Cancel {
                connection_path,
                setting,
            } => self.requests.cancel_setting(&connection_path, &setting),
        }
        self.publish(ctx);
    }

    /// A new network's join came back: its profile is followed until the activation ends. One
    /// that the old owner of NetworkManager's name answered went with it.
    fn joined(&mut self, joined: Result<Joined, JoinFailed>, ctx: &mut Ctx<Self>) {
        let Joined {
            owner,
            profile,
            active,
            pending,
        } = match joined {
            Ok(joined) => joined,
            Err(JoinFailed { pending, failure }) => {
                pending.fail(failure);
                return;
            }
        };
        if owner != self.owner {
            pending.fail(Failure::new(
                NetworkFailureReason::Unavailable,
                "NetworkManager restarted",
            ));
            return;
        }
        self.joins.push(&mut self.store, profile, active, pending);
        self.publish(ctx);
    }
}

/// What a join of a network without a saved connection is told.
struct NewJoin {
    owner: OwnedUniqueName,
    device: InterfaceName,
    device_path: Path,
    ssid: String,
    security: Security,
    password: Option<Secret>,
    pending: Attempt<NetworkFailureReason>,
}

/// Adds a connection for the strongest access point of the network, with the security the list
/// showed, and activates it. `candidates` are the device's access points, with what the store
/// holds of each; the others are read now. Refusals and a network that can't be joined are logged.
async fn join_new(
    connection: &Connection,
    join: NewJoin,
    candidates: Vec<(Path, Option<objects::AccessPoint>)>,
) -> Result<Joined, JoinFailed> {
    let NewJoin {
        owner,
        device,
        device_path,
        ssid,
        security,
        password,
        pending,
    } = join;
    let failed = |pending, reason, detail: &str| JoinFailed {
        pending,
        failure: Failure::new(reason, detail),
    };
    let read = read_unread(connection, candidates).await;
    let Some((path, access_point)) = strongest(read, &ssid, security) else {
        warn!(%device, ssid, ?security, "no access point of this name and security in range, dropped a connect");
        return Err(failed(
            pending,
            NetworkFailureReason::SsidNotFound,
            "no network of this name and security is in range",
        ));
    };
    let Some(settings) = new_wifi(&access_point, password.as_ref()) else {
        warn!(
            %device,
            ssid,
            security = ?access_point.security,
            "joining needs settings this shell doesn't make, dropped a connect"
        );
        return Err(failed(
            pending,
            NetworkFailureReason::Invalid,
            "joining this kind of network needs settings the shell doesn't make",
        ));
    };
    debug!(%device, ssid, "adding a connection");
    // in memory until the network connects, so that a mistyped password isn't kept
    let options = HashMap::from([("persist", Variant::from("memory"))]);
    let added =
        dbus::add_and_activate_connection2(connection, &settings, &device_path, &path, &options);
    match added.await {
        Ok((profile, active, _result)) => Ok(Joined {
            owner,
            profile: profile.into_inner(),
            active: active.into_inner(),
            pending,
        }),
        Err(error) => {
            warn!(
                error = error_chain(&error),
                "NetworkManager refused joining a Wi-Fi network"
            );
            Err(JoinFailed {
                pending,
                failure: refine(&error),
            })
        }
    }
}

/// The access points that are read, in the order given: those not held yet are read with calls,
/// all at once. One that can't be read is left out.
async fn read_unread(
    connection: &Connection,
    candidates: Vec<(Path, Option<objects::AccessPoint>)>,
) -> Vec<(Path, objects::AccessPoint)> {
    let mut slots = candidates;
    let mut reads = JoinSet::new();
    for (index, (path, held)) in slots.iter().enumerate() {
        if held.is_none() {
            let connection = connection.clone();
            let path = path.clone();
            reads.spawn(async move {
                let read = objects::read_access_point(&connection, &path).await;
                (index, read)
            });
        }
    }
    while let Some(joined) = reads.join_next().await {
        let Ok((index, read)) = joined else {
            continue;
        };
        match read {
            Ok(access_point) => {
                if let Some((_, slot)) = slots.get_mut(index) {
                    *slot = Some(access_point);
                }
            }
            Err(error) => debug!(
                error = error_chain(&error),
                "can't read an access point, left out"
            ),
        }
    }
    slots
        .into_iter()
        .filter_map(|(path, access_point)| Some((path, access_point?)))
        .collect()
}

/// The strongest access point named `ssid` with `security`; the first of equal strength.
fn strongest(
    access_points: impl IntoIterator<Item = (Path, objects::AccessPoint)>,
    ssid: &str,
    security: Security,
) -> Option<(Path, objects::AccessPoint)> {
    let mut strongest: Option<(Path, objects::AccessPoint)> = None;
    for (path, access_point) in access_points {
        let stronger = strongest
            .as_ref()
            .is_none_or(|(_, kept)| access_point.strength > kept.strength);
        let wanted =
            access_point.security == security && objects::display_ssid(&access_point.ssid) == ssid;
        if wanted && stronger {
            strongest = Some((path, access_point));
        }
    }
    strongest
}

/// The settings of a new connection to `access_point`: its SSID, and the key management its
/// security takes with the password. `None` for WEP and enterprise networks.
fn new_wifi<'a>(
    access_point: &objects::AccessPoint,
    password: Option<&'a Secret>,
) -> Option<NewSettings<'a>> {
    let key_management = match access_point.security {
        Security::Open => None,
        Security::EnhancedOpen => Some("owe"),
        Security::Personal if access_point.sae_only => Some("sae"),
        Security::Personal => Some("wpa-psk"),
        Security::Wep | Security::Enterprise => return None,
    };
    let mut settings = NewSettings::new();
    settings.insert(
        "802-11-wireless",
        HashMap::from([("ssid", Variant::from(access_point.ssid.clone()))]),
    );
    if let Some(key_management) = key_management {
        let mut security = HashMap::from([("key-mgmt", Variant::from(key_management))]);
        if access_point.security == Security::Personal
            && let Some(password) = password
        {
            security.insert("psk", Variant::from(password.expose()));
        }
        settings.insert("802-11-wireless-security", security);
    }
    Some(settings)
}

impl Network {
    fn bring_up(
        &mut self,
        uuid: ConnectionUuid,
        ctx: &mut Ctx<Self>,
    ) -> Done<NetworkFailureReason> {
        let Some(saved) = self.store.saved_path(&uuid).cloned() else {
            return Err(Failure::new(
                NetworkFailureReason::NotFound,
                "no such saved connection",
            ));
        };
        if self.store.is_up_or_coming_up(&uuid) {
            // as wanted already
            return Ok(());
        }
        debug!(%uuid, "activating");
        let connection = self.connection().clone();
        let pending = ctx.attempt();
        ctx.spawn_in(
            Lane::Connection(uuid),
            async move { dbus::activate_connection(&connection, &saved, &NONE, &NONE).await },
            move |this: &mut Self, taken: zbus::Result<OwnedObjectPath>, ctx: &mut Ctx<Self>| {
                this.follow(taken, Some(pending), true, ctx);
            },
        );
        Ok(())
    }

    fn take_down(&mut self, uuid: ConnectionUuid, ctx: &mut Ctx<Self>) {
        let active: Vec<Path> = self
            .store
            .active_paths(&uuid)
            .into_iter()
            .cloned()
            .collect();
        if active.is_empty() {
            // as wanted already
            return;
        }
        debug!(%uuid, "deactivating");
        let connection = self.connection().clone();
        let pending = ctx.attempt();
        ctx.spawn_in(
            Lane::Connection(uuid),
            async move {
                let mut taken = Vec::new();
                for path in active {
                    let deactivated = dbus::deactivate_connection(&connection, &path).await;
                    taken.push((path, deactivated));
                }
                taken
            },
            move |this: &mut Self, taken: Vec<(Path, zbus::Result<()>)>, ctx: &mut Ctx<Self>| {
                let mut pending = Some(pending);
                let last = taken.len().saturating_sub(1);
                for (at, (path, result)) in taken.into_iter().enumerate() {
                    match result {
                        // the attempt ends with the last one going down
                        Ok(()) => {
                            let pending = if at == last { pending.take() } else { None };
                            this.activations.insert(
                                path,
                                Followed {
                                    pending,
                                    up: false,
                                    seen: false,
                                },
                            );
                        }
                        Err(error) => {
                            if let Some(pending) = pending.take() {
                                pending.fail(refine(&error));
                            }
                        }
                    }
                }
                this.publish(ctx);
            },
        );
    }

    /// An activation call came back: its active connection is followed until it ends, and
    /// `pending` ends with it; a refusal fails the attempt.
    fn follow(
        &mut self,
        taken: zbus::Result<OwnedObjectPath>,
        pending: Option<Attempt<NetworkFailureReason>>,
        up: bool,
        ctx: &mut Ctx<Self>,
    ) {
        match taken {
            Ok(active) => {
                self.activations.insert(
                    active.into_inner(),
                    Followed {
                        pending,
                        up,
                        seen: false,
                    },
                );
                self.publish(ctx);
            }
            Err(error) => {
                if let Some(pending) = pending {
                    pending.fail(refine(&error));
                }
            }
        }
    }

    /// Ends the attempts whose activation ended as the store has it, and follows the activations
    /// NetworkManager started on its own for the attempts a window watches.
    fn settle_activations(&mut self, ctx: &mut Ctx<Self>) {
        for (path, uuid) in self.store.activating() {
            if self.activations.contains_key(&path) {
                continue;
            }
            let pending = ctx.begin_attempt::<NetworkView, _, _>(&SetActive {
                saved_connection_id: uuid.0.clone(),
                active: true,
            });
            self.activations.insert(
                path,
                Followed {
                    pending,
                    up: true,
                    seen: false,
                },
            );
        }
        let store = &self.store;
        self.activations.retain(|path, followed| {
            let state = store.active_state(path);
            followed.seen |= state.is_some();
            let ended = match (followed.up, state) {
                (true, Some(ActiveState::Activated))
                | (false, Some(ActiveState::Deactivated) | None) => Some(Ok(())),
                (true, Some(ActiveState::Deactivated)) => Some(Err(store.failure_of(path))),
                (true, None) if followed.seen => Some(Err(None)),
                _ => None,
            };
            let Some(ended) = ended else {
                return true;
            };
            if let Some(pending) = followed.pending.take() {
                match ended {
                    Ok(()) => pending.done(),
                    Err(reason) => pending.fail(activation_failed(reason)),
                }
            }
            false
        });
    }
}

/// How an activation that ended without coming up failed: with the device's reason when one
/// failed, else with no more than that it didn't come up.
fn activation_failed(reason: Option<NetworkFailureReason>) -> Failure<NetworkFailureReason> {
    let reason = reason.unwrap_or_default();
    Failure::new(reason, reason.line())
}

/// What NetworkManager's refusal of a call says, on top of the shared reasons: its own error
/// names for a connection or device that isn't there, a refusal by policy, and settings it
/// can't use.
fn refine(error: &zbus::Error) -> Failure<NetworkFailureReason> {
    let mut failure = atria_dbus::failure::<NetworkFailureReason>(error);
    let own = error_name(error)
        .as_deref()
        .and_then(|name| name.strip_prefix("org.freedesktop.NetworkManager."))
        .map(|name| match name {
            "UnknownConnection" | "UnknownDevice" => NetworkFailureReason::NotFound,
            "PermissionDenied" => NetworkFailureReason::NotAllowed,
            "Device.NotAllowed" | "Device.ConnectionNotAvailable" | "Device.InvalidConnection" => {
                NetworkFailureReason::Invalid
            }
            _ => failure.reason,
        });
    if let Some(reason) = own {
        failure.reason = reason;
    }
    failure
}

/// Logs a call NetworkManager refused.
async fn refused<T>(action: &str, call: impl Future<Output = zbus::Result<T>>) {
    if let Err(error) = answered(call).await {
        warn!(
            error = error_chain(&error),
            "NetworkManager refused {action}"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use atria_core::actor::{Actor as _, Demand};

    use atria_headless_fakes::network::{ClientCall, NetworkManager};
    use atria_test_support::PrivateBus;

    use super::*;

    const ONE_WIFI: &str = "[[device]]\ninterface = \"wlan0\"\nkind = \"wifi\"\n";

    async fn started(bus: &PrivateBus) -> (Network, Ctx<Network>) {
        let config = NetworkConfig::new(Backends {
            system_bus: bus.address.clone(),
            traffic: PathBuf::from("/nonexistent"),
        });
        let mut ctx = Ctx::detached();
        let network = Network::start(&config, &mut ctx).await.unwrap();
        (network, ctx)
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_its_calls_settle_into_the_ctx() {
        let bus = PrivateBus::start();
        let (_nm, mut calls) = NetworkManager::start(&bus.address, ONE_WIFI).await.unwrap();
        let (mut network, mut ctx) = started(&bus).await;
        assert_eq!(ctx.published().devices.len(), 1);
        assert!(ctx.published().wireless_enabled);

        network.set_wireless_enabled(SetWirelessEnabled { enabled: false }, &mut ctx);
        Ctx::settle(&mut network, &mut ctx).await.unwrap();
        assert_eq!(
            calls.recv().await,
            Some(ClientCall::SetWirelessEnabled(false))
        );
        // a mirror's change is a handler too
        while ctx.published().wireless_enabled {
            let changes = poll_fn(|context| network.mirror.poll_changed(context)).await;
            network.mirror_changed(changes, &mut ctx).await.unwrap();
        }
    }

    #[tokio::test]
    async fn work_for_is_a_table_of_demand_and_state() {
        let bus = PrivateBus::start();
        let (_nm, _calls) = NetworkManager::start(&bus.address, ONE_WIFI).await.unwrap();
        let (mut network, _ctx) = started(&bus).await;
        let owner = format!("{:?}", network.owner);
        let demand = |access_points: bool, agent: bool, traffic: &[&str]| {
            let mut demand = Demand::default();
            if access_points {
                demand = demand.read(NetworkView::ACCESS_POINTS);
            }
            if agent {
                demand = demand.place(NetworkSecretAgent);
            }
            traffic.iter().fold(demand, |demand, device| {
                demand.query(Traffic {
                    device_id: (*device).into(),
                })
            })
        };
        let always = ["owners", "mirror", "agent"];
        let cases = [
            (demand(false, false, &[]), vec![]),
            (
                demand(true, false, &[]),
                vec!["access-points[()](held, ())".to_owned()],
            ),
            (
                demand(false, true, &["wlan0", "eth0", "wlan0"]),
                vec![
                    "traffic[()](1s, {InterfaceName(\"eth0\"), InterfaceName(\"wlan0\")})"
                        .to_owned(),
                    format!("agent[{owner}](held, ())"),
                ],
            ),
        ];
        for (demand, extra) in cases {
            let mut expected: Vec<String> = always.map(str::to_owned).to_vec();
            expected.extend(extra);
            assert_eq!(network.work_for(&demand).described(), expected);
        }
        // a rescan is state: the scan timer follows it
        network.rescan(Rescan);
        assert!(
            network
                .work_for(&demand(false, false, &[]))
                .described()
                .contains(&"scan(at)".to_owned())
        );
    }

    fn join() -> Join {
        Join {
            profile: Path::from_static_str_unchecked("/p"),
            active: Path::from_static_str_unchecked("/a"),
            seen: false,
            pending: None,
        }
    }

    fn path(path: &str) -> Path {
        Path::try_from(path.to_owned()).unwrap()
    }

    /// A store whose manager lists `active`, at `state`, or doesn't list it.
    fn holding(active: Option<ActiveState>) -> Store {
        let mut store = Store::default();
        if let Some(state) = active {
            let active = objects::Active {
                id: "office".into(),
                uuid: "uuid-office".into(),
                kind: Some(crate::state::ConnectionKind::Wifi),
                state,
                default_route: false,
                external: false,
                devices: Vec::new(),
            };
            store.insert(Object::Active(path("/a")), objects::Read::Active(active));
        }
        store
    }

    #[test]
    fn a_join_whose_activation_was_read_before_its_answer_ends_when_it_vanishes() {
        let mut store = holding(Some(ActiveState::Activating));
        let mut joins = Joins::default();
        joins.push(
            &mut store,
            path("/p"),
            path("/a"),
            Ctx::<Network>::detached().attempt(),
        );
        assert!(store.unsaved.contains(&path("/p")), "pending, so not saved");
        // the next batch brings the end and the manager's list without it: the store drops it
        store.remove(&Object::Active(path("/a")));
        joins.watch(&mut store);
        assert_eq!(joins.ended, [(path("/p"), Ending::Delete)]);
        assert!(store.unsaved.is_empty());
    }

    #[test]
    fn a_join_answered_before_its_activation_was_read_waits_for_it() {
        let mut store = holding(None);
        let mut joins = Joins::default();
        joins.push(
            &mut store,
            path("/p"),
            path("/a"),
            Ctx::<Network>::detached().attempt(),
        );
        joins.watch(&mut store);
        assert_eq!(joins.ended, [], "listed a moment after the answer");
        let mut store = holding(Some(ActiveState::Activated));
        joins.watch(&mut store);
        assert_eq!(joins.ended, [(path("/p"), Ending::Save)]);
    }

    #[test]
    fn a_join_is_saved_when_it_comes_up_and_deleted_when_it_ends_otherwise() {
        let mut join = join();
        assert_eq!(join.ending(None), None);
        assert_eq!(join.ending(Some(ActiveState::Activating)), None);
        assert_eq!(
            join.ending(Some(ActiveState::Activated)),
            Some(Ending::Save)
        );
        assert_eq!(
            join.ending(Some(ActiveState::Deactivated)),
            Some(Ending::Delete)
        );
        // gone from the manager's list after it was read
        assert_eq!(join.ending(None), Some(Ending::Delete));
    }

    fn named(ssid: &str, strength: u8, security: Security) -> (Path, objects::AccessPoint) {
        let path = Path::try_from(format!("/ap/{ssid}/{strength}")).unwrap();
        let access_point = objects::AccessPoint {
            ssid: ssid.as_bytes().to_vec(),
            strength,
            frequency: 2412,
            security,
            sae_only: false,
        };
        (path, access_point)
    }

    #[test]
    fn the_strongest_access_point_of_the_name_and_security_is_joined() {
        let list = vec![
            named("office", 30, Security::Personal),
            named("office", 80, Security::Open),
            named("office", 60, Security::Personal),
            named("office", 60, Security::Personal),
            named("campus", 99, Security::Personal),
        ];
        let (path, access_point) = strongest(list.clone(), "office", Security::Personal).unwrap();
        assert_eq!(access_point.strength, 60);
        // of equal strength, the first
        assert_eq!(path, list[2].0);
        assert!(strongest(list, "elsewhere", Security::Personal).is_none());
    }

    fn access_point(security: Security, sae_only: bool) -> objects::AccessPoint {
        objects::AccessPoint {
            ssid: b"home".to_vec(),
            strength: 70,
            frequency: 2412,
            security,
            sae_only,
        }
    }

    fn setting<'a>(
        settings: &'a NewSettings<'_>,
        group: &str,
        key: &str,
    ) -> Option<&'a Variant<'a>> {
        settings.get(group)?.get(key)
    }

    #[test]
    fn a_personal_network_takes_the_password_as_psk() {
        let password = Secret::from("hunter2");
        let settings = new_wifi(&access_point(Security::Personal, false), Some(&password)).unwrap();
        assert_eq!(
            setting(&settings, "802-11-wireless", "ssid"),
            Some(&Variant::from(b"home".to_vec()))
        );
        assert_eq!(
            setting(&settings, "802-11-wireless-security", "key-mgmt"),
            Some(&Variant::from("wpa-psk"))
        );
        assert_eq!(
            setting(&settings, "802-11-wireless-security", "psk"),
            Some(&Variant::from("hunter2"))
        );

        let wpa3 = new_wifi(&access_point(Security::Personal, true), Some(&password)).unwrap();
        assert_eq!(
            setting(&wpa3, "802-11-wireless-security", "key-mgmt"),
            Some(&Variant::from("sae"))
        );
        // without a password, NetworkManager asks a secret agent
        let asking = new_wifi(&access_point(Security::Personal, false), None).unwrap();
        assert_eq!(setting(&asking, "802-11-wireless-security", "psk"), None);
    }

    #[test]
    fn open_networks_take_no_password_and_wep_and_enterprise_none_at_all() {
        let password = Secret::from("ignored");
        let open = new_wifi(&access_point(Security::Open, false), Some(&password)).unwrap();
        assert!(!open.contains_key("802-11-wireless-security"));
        let owe = new_wifi(
            &access_point(Security::EnhancedOpen, false),
            Some(&password),
        )
        .unwrap();
        assert_eq!(
            setting(&owe, "802-11-wireless-security", "key-mgmt"),
            Some(&Variant::from("owe"))
        );
        assert_eq!(setting(&owe, "802-11-wireless-security", "psk"), None);
        assert!(new_wifi(&access_point(Security::Wep, false), Some(&password)).is_none());
        assert!(new_wifi(&access_point(Security::Enterprise, false), Some(&password)).is_none());
    }
}
