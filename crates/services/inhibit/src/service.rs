//! The [`Inhibit`] service, an actor behind the `Idle` global: the compositor's idle
//! notifications, and who keeps the session from idling.
//!
//! **What runs when:** the connection to the compositor reads its registry from the start; a
//! notification exists per timeout a binding asks about. While a `Logic` window places
//! [`IdleInhibitorServer`] the actor serves `org.freedesktop.ScreenSaver` and follows the
//! session's `LockedHint` for the clients that ask for it. logind's idle blocks are read only
//! while a counting window reads what they feed.
//!
//! **What holds the actor up:** the start's round trip to the compositor (on the blocking pool),
//! the placement of the server, and the reads of logind that follow a window's first read of the
//! inhibitors; each call is bounded by the 5 s timeout. Calls of clients are answered one at a
//! time, in the order they come, and the actor's own waits are on a second connection, so a
//! client that sends many calls at once never keeps the actor from reading replies.

use std::collections::BTreeSet;
use std::mem;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::service;
use atria_core::error_chain;
use atria_dbus::{Bus, Name, Owners};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zbus::fdo::{self, RequestNameFlags, RequestNameReply};
use zbus::names::{BusName, OwnedBusName};

use crate::Error;
use crate::error::Source;
use crate::held::HeldSet;
use crate::logind::{LockedHint, Logind};
use crate::notify::Notifier;
use crate::server::{NAME, PATHS, Request, Server};
use crate::state::{IdleFor, IdleInhibitorServer, IdleView, InhibitState, Inhibitor};

/// How many calls wait for the actor; the handlers wait when it's full.
const REQUEST_QUEUE: usize = 16;

/// Where the service finds its buses and the compositor, and who it is. Explicit, so that a test
/// can't reach the real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the session bus, where `org.freedesktop.ScreenSaver` is served.
    pub session_bus: String,
    /// The D-Bus address of the system bus, where logind's idle blocks are read.
    pub system_bus: String,
    /// The user id of the account the shell runs as: logind's idle blocks of this account, of
    /// root and of the system's services count, those of other accounts don't.
    pub uid: u32,
    /// The compositor's socket, where the idle notifications come from; `None` for none, which
    /// leaves `Idle` unavailable.
    pub compositor: Option<PathBuf>,
}

impl Backends {
    /// The machine's own: the buses at `$DBUS_SESSION_BUS_ADDRESS` and `$DBUS_SYSTEM_BUS_ADDRESS`,
    /// or their standard addresses, the compositor at `$WAYLAND_DISPLAY`, and this process's
    /// user.
    #[must_use]
    pub fn system() -> Self {
        Self {
            session_bus: atria_dbus::session_bus_address(),
            system_bus: atria_dbus::system_bus_address(),
            uid: rustix::process::getuid().as_raw(),
            compositor: atria_protocols::compositor_socket(),
        }
    }
}

/// What the service keeps across its runs: its backends, and what clients hold. Their cookies
/// outlive a restart of the run, and their names are followed again when the next one starts. A
/// clone shares what is held.
#[derive(Debug, Clone)]
pub struct InhibitConfig {
    backends: Backends,
    kept: Arc<Mutex<Kept>>,
}

impl InhibitConfig {
    /// The config for `backends`, usually [`Backends::system`].
    #[must_use]
    pub fn new(backends: Backends) -> Self {
        Self {
            backends,
            kept: Arc::default(),
        }
    }
}

/// What clients hold, and the bus they hold it on: unique names are unique only within one bus
/// instance, so another bus knows none of these holders.
#[derive(Debug, Default)]
struct Kept {
    held: HeldSet,
    bus_id: Option<String>,
}

/// The idle service. A run reads the compositor's registry, binds the idle notifier while a
/// timeout is asked about, and, while an [`IdleInhibitorServer`] is placed, owns
/// `org.freedesktop.ScreenSaver` on the session bus without replacing anyone (while another
/// program owns it the run goes on without serving, and takes the name when that program leaves),
/// keeps one inhibitor per `Inhibit` call until its `UnInhibit` or until its sender leaves the
/// bus, and, while a window reads the inhibitors, follows logind's `BlockInhibited` for `idle`.
/// Fails with:
///
/// - [`Error::Connect`], [`Error::RequestName`], [`Error::Names`], [`Error::BusId`],
///   [`Error::Disconnected`], [`Error::Compositor`]: [`Recovery::Retry`](atria_core::Recovery).
///
/// A compositor that can't be reached at the start, or a logind that can't be reached, isn't an
/// error: `Idle` is unavailable, or the service goes on without logind's locks.
#[derive(Debug)]
pub struct Inhibit {
    backends: Backends,
    kept: Arc<Mutex<Kept>>,
    /// The connection to the compositor; `None` when it couldn't be made.
    notifier: Option<Notifier>,
    /// The system bus, `None` before it is needed and when it can't be reached.
    system: Option<Bus>,
    /// Follows logind's idle blocks while a window reads them.
    logind: Option<Logind>,
    logind_rows: Vec<Inhibitor>,
    /// The connection that serves the name, while an [`IdleInhibitorServer`] is placed.
    served: Option<Served>,
    /// Numbers the served connections, so that the end of an old one isn't taken for the end of
    /// the current one.
    serial: u64,
}

/// A served connection and what follows it.
#[derive(Debug)]
struct Served {
    connection: zbus::Connection,
    requests: mpsc::Receiver<Request>,
    /// Who owns the unique name of each client that holds an inhibitor.
    owners: Owners,
    /// Given back to `kept` when the connection ends, however it ends.
    held: HeldSet,
    bus_id: String,
    kept: Arc<Mutex<Kept>>,
    hint: Option<LockedHint>,
    /// Whether this connection owns `org.freedesktop.ScreenSaver`, so the programs' calls reach
    /// it.
    serving: bool,
    /// What `GetActive` answers; `ActiveChanged` is sent when it changes.
    locked: Arc<AtomicBool>,
    serial: u64,
}

impl Drop for Served {
    fn drop(&mut self) {
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Kept {
            held: mem::take(&mut self.held),
            bus_id: Some(mem::take(&mut self.bus_id)),
        };
    }
}

#[service(
    state = InhibitState,
    view = IdleView,
    queries(IdleFor),
    activities(IdleInhibitorServer)
)]
impl Inhibit {
    async fn start(config: &InhibitConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let notifier = match &config.backends.compositor {
            Some(socket) => match Notifier::connect(socket).await {
                Ok(notifier) => Some(notifier),
                Err(error) => {
                    warn!(
                        error = error_chain(&error),
                        "the compositor can't be reached; Idle is not supported"
                    );
                    None
                }
            },
            None => None,
        };
        let inhibit = Self {
            backends: config.backends.clone(),
            kept: Arc::clone(&config.kept),
            notifier,
            system: None,
            logind: None,
            logind_rows: Vec::new(),
            served: None,
            serial: 0,
        };
        inhibit.publish(ctx);
        Ok(inhibit)
    }

    /// The compositor's events, always; the notifications of the timeouts asked about; while a
    /// server is placed, the applications' calls and, once it is served, the owners of the names
    /// and the session's lock; logind's idle blocks while a window reads the inhibitors or asks
    /// for `idle-for`.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        if self.notifier.is_some() {
            work.source("compositor", Self::poll_compositor, Self::compositor_moved);
        }
        let timeouts = timeouts_asked(demand);
        if self.notifier.is_some() && !timeouts.is_empty() {
            work.held_with(
                "notifications",
                (),
                timeouts.clone(),
                Self::watch_timeouts,
                Self::unwatch_timeouts,
            )
            .on_update(Self::watch_timeouts);
        }
        if demand.placed::<IdleInhibitorServer>().is_some() {
            work.held("server", Self::serve, Self::unserve);
            if let Some(served) = &self.served {
                work.source("requests", Self::poll_requests, Self::request)
                    .source("owners", Self::poll_owners, Self::owner_moved);
                if served.hint.is_some() {
                    work.source("hint", Self::poll_hint, Self::hint_moved);
                }
            }
        }
        if demand.reads(IdleView::INHIBITED)
            || demand.reads(IdleView::INHIBITORS)
            || !timeouts.is_empty()
        {
            work.held("logind", Self::follow_logind, Self::drop_logind);
            if self.logind.is_some() {
                work.source(
                    "logind-changes",
                    Self::poll_logind,
                    Self::logind_moved,
                );
            }
        }
        work
    }
}

/// Whether `idle-for(timeout)` is true: the compositor called the user idle after `timeout`, and
/// nothing inhibits.
fn is_idle(inhibited: bool, timeout: Duration, idle: &BTreeSet<Duration>) -> bool {
    !inhibited && !timeout.is_zero() && idle.contains(&timeout)
}

/// The timeouts the bindings ask about, each once; a timeout of 0 is none.
fn timeouts_asked(demand: &DemandOf<Inhibit>) -> BTreeSet<Duration> {
    demand
        .queries::<IdleFor>()
        .map(|ask| ask.timeout)
        .filter(|timeout| !timeout.is_zero())
        .collect()
}

impl Inhibit {
    fn poll_compositor(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        match self.notifier.as_mut() {
            Some(notifier) => notifier.poll(cx),
            None => Poll::Pending,
        }
    }

    /// The compositor sent something, or the connection broke.
    fn compositor_moved(
        &mut self,
        read: Result<(), Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        read?;
        self.publish(ctx);
        Ok(())
    }

    /// The timeouts asked about changed: one notification for each.
    fn watch_timeouts(
        &mut self,
        timeouts: &BTreeSet<Duration>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        if let Some(notifier) = &mut self.notifier {
            notifier.watch(timeouts)?;
        }
        self.publish(ctx);
        Ok(())
    }

    /// No timeout is asked about any more, or the run ends.
    fn unwatch_timeouts(&mut self, ctx: &mut Ctx<Self>) {
        if let Some(notifier) = &mut self.notifier {
            notifier.release();
        }
        self.publish(ctx);
    }

    /// Serves `org.freedesktop.ScreenSaver`, or waits for its owner to leave.
    async fn serve(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let backends = self.backends.clone();
        let (requests_sender, requests) = mpsc::channel(REQUEST_QUEUE);
        let [path, other_path] = PATHS;
        let connect_failed = |source: zbus::Error| Error::Connect {
            address: backends.session_bus.clone(),
            source: Box::new(source),
        };
        let locked = Arc::new(AtomicBool::new(false));
        let connection = Bus::serving(backends.session_bus.as_str())
            .serve_at(
                path,
                Server::new(requests_sender.clone(), Arc::clone(&locked)),
            )
            .serve_at(
                other_path,
                Server::new(requests_sender, Arc::clone(&locked)),
            )
            .build()
            .await
            .map_err(connect_failed)?;
        // after the objects are served, so no call arrives before there is a handler
        let reply = connection
            .request_name_with_flags(NAME, RequestNameFlags::DO_NOT_QUEUE)
            .await;
        let serving = match reply {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => true,
            Err(zbus::Error::NameTaken) | Ok(_) => {
                let owner = describe_owner(&connection).await;
                warn!(
                    owner,
                    "another program owns org.freedesktop.ScreenSaver; waiting for it to leave"
                );
                false
            }
            Err(error) => return Err(Error::RequestName(Box::new(error))),
        };

        // a connection of its own: the handlers wait for the actor, so the actor can't wait for a
        // reply that the serving connection's reader would have to read
        let watch = Bus::connect(&backends.session_bus)
            .await
            .map_err(Error::Names)?;
        let bus_id = bus_id(&watch).await?;
        let held = {
            let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            let mut held = mem::take(&mut kept.held);
            if kept.bus_id.as_ref().is_some_and(|before| *before != bus_id) {
                held.forget_all();
            }
            held
        };
        let hint = match self.system_bus().await {
            Some(bus) => follow_hint(&bus).await,
            None => None,
        };
        self.serial += 1;
        let serial = self.serial;
        let mut served = Served {
            owners: Owners::follow(&watch, &[Name::Exact(NAME)])
                .await
                .map_err(Error::Names)?,
            serving,
            connection: connection.clone(),
            requests,
            held,
            bus_id,
            kept: Arc::clone(&self.kept),
            hint,
            locked,
            serial,
        };
        served.follow_holders().await?;
        served.read_hint().await;
        // the owner may have left between the request and the subscription
        served.take_name_if_free().await?;
        if served.serving {
            info!("serving org.freedesktop.ScreenSaver");
        }
        self.served = Some(served);
        ctx.spawn(
            async move {
                connection.closed().await;
                serial
            },
            Self::disconnected,
        );
        self.publish(ctx);
        Ok(())
    }

    /// No server is placed, or the run ends: the connection closes at once, so a placement later
    /// doesn't queue behind it for the name. What clients held is forgotten when no server is
    /// placed: they can't end it any more. A run that ends while one is placed gives it to the
    /// next run.
    async fn unserve(&mut self, ctx: &mut Ctx<Self>) {
        let Some(mut served) = self.served.take() else {
            return;
        };
        if ctx.demand().placed::<IdleInhibitorServer>().is_none() {
            served.held.forget_all();
        }
        let connection = served.connection.clone();
        drop(served);
        if let Err(error) = connection.close().await {
            debug!(error = error_chain(&error), "closing the bus connection");
        }
        self.publish(ctx);
    }

    /// A served connection closed: the run ends, unless it was closed on purpose.
    fn disconnected(&mut self, serial: u64, _ctx: &mut Ctx<Self>) -> Result<(), Error> {
        if self
            .served
            .as_ref()
            .is_some_and(|served| served.serial == serial)
        {
            return Err(Error::Disconnected);
        }
        Ok(())
    }

    fn poll_requests(&mut self, cx: &mut Context<'_>) -> Poll<Option<Request>> {
        match self.served.as_mut() {
            Some(served) => served.requests.poll_recv(cx),
            None => Poll::Pending,
        }
    }

    fn poll_owners(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<BTreeSet<String>, atria_dbus::Error>> {
        match self.served.as_mut() {
            Some(served) => served.owners.poll_changed(cx),
            None => Poll::Pending,
        }
    }

    fn poll_hint(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Source>> {
        match self.served.as_mut().and_then(|served| served.hint.as_mut()) {
            Some(hint) => hint.poll_changed(cx),
            None => Poll::Pending,
        }
    }

    fn poll_logind(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Source>> {
        match self.logind.as_mut() {
            Some(logind) => logind.poll_changed(cx),
            None => Poll::Pending,
        }
    }

    async fn request(
        &mut self,
        request: Option<Request>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let (Some(request), Some(served)) = (request, self.served.as_mut()) else {
            return Err(Error::Disconnected);
        };
        match request {
            Request::Inhibit {
                sender,
                application,
                reason,
                cookie,
            } => {
                let cookie_for = served.inhibit(&sender, &application, &reason).await?;
                debug!(sender, application, ?cookie_for, "Inhibit");
                if cookie.send(cookie_for).is_err() {
                    debug!("the caller left before its cookie came");
                }
            }
            Request::UnInhibit {
                sender,
                cookie,
                known,
            } => {
                let found = served.held.release(&sender, cookie);
                debug!(sender, cookie, found, "UnInhibit");
                served.unfollow_unless_held(&sender);
                if known.send(found).is_err() {
                    debug!("the caller left before the answer");
                }
            }
        }
        self.publish(ctx);
        Ok(())
    }

    async fn owner_moved(
        &mut self,
        moved: Result<BTreeSet<String>, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let names = moved.map_err(|_gone| Error::Disconnected)?;
        let Some(served) = self.served.as_mut() else {
            return Ok(());
        };
        for name in names {
            if name == NAME {
                served.take_name_if_free().await?;
            } else if served.owners.owner(&name).is_none() {
                served.left(&name);
            }
        }
        self.publish(ctx);
        Ok(())
    }

    async fn hint_moved(
        &mut self,
        changed: Result<(), Source>,
        _ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some(served) = self.served.as_mut() else {
            return Ok(());
        };
        match changed {
            Ok(()) => served.read_hint().await,
            Err(error) => {
                warn!(
                    error = error_chain(error.as_ref()),
                    "logind is gone; GetActive answers false"
                );
                served.hint = None;
                served.set_locked(false).await;
            }
        }
        Ok(())
    }

    /// The system bus, connected the first time it is needed.
    async fn system_bus(&mut self) -> Option<Bus> {
        if self.system.is_none() {
            self.system = connect_system(&self.backends.system_bus).await;
        }
        self.system.clone()
    }

    /// Starts following logind's idle blocks and reads them.
    async fn follow_logind(&mut self, ctx: &mut Ctx<Self>) {
        let Some(system) = self.system_bus().await else {
            return;
        };
        match Logind::connect(&system).await {
            Ok(logind) => self.logind = Some(logind),
            Err(error) => {
                warn!(
                    error = error_chain(error.as_ref()),
                    "logind can't be asked; only org.freedesktop.ScreenSaver counts"
                );
                return;
            }
        }
        self.read_logind().await;
        self.publish(ctx);
    }

    /// Stops following logind: no window reads its locks.
    fn drop_logind(&mut self, ctx: &mut Ctx<Self>) {
        self.logind = None;
        self.logind_rows.clear();
        self.publish(ctx);
    }

    async fn read_logind(&mut self) {
        let Some(logind) = &self.logind else { return };
        match logind.blocking(self.backends.uid).await {
            Ok(rows) => self.logind_rows = rows,
            Err(error) => {
                warn!(
                    error = error_chain(error.as_ref()),
                    "reading logind's idle blocks"
                );
                self.logind_rows.clear();
            }
        }
    }

    async fn logind_moved(
        &mut self,
        changed: Result<(), Source>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        match changed {
            Ok(()) => self.read_logind().await,
            Err(error) => {
                warn!(
                    error = error_chain(error.as_ref()),
                    "logind is gone; its idle blocks don't count"
                );
                self.logind = None;
                self.logind_rows.clear();
            }
        }
        self.publish(ctx);
        Ok(())
    }

    /// Publishes the state, and answers each timeout asked about: idle, and nothing inhibits.
    fn publish(&self, ctx: &mut Ctx<Self>) {
        let inhibitors: Vec<Inhibitor> = self
            .served
            .iter()
            .flat_map(|served| served.held.rows())
            .chain(self.logind_rows.iter().cloned())
            .collect();
        let inhibited = !inhibitors.is_empty();
        ctx.publish(InhibitState {
            idle_supported: self.notifier.as_ref().is_some_and(Notifier::supported),
            inhibitors_available: self.served.is_some() || self.logind.is_some(),
            serving: self.served.as_ref().is_some_and(|served| served.serving),
            inhibitors,
        });
        let asks: Vec<IdleFor> = ctx.demand().queries::<IdleFor>().cloned().collect();
        let idle = self
            .notifier
            .as_ref()
            .filter(|notifier| notifier.supported())
            .map(Notifier::idle);
        for ask in asks {
            let idle = idle.is_some_and(|idle| is_idle(inhibited, ask.timeout, idle));
            ctx.answer(&ask, idle);
        }
    }
}

impl Served {
    /// Follows the owners of the inhibitors an earlier run left, and drops those whose owner left
    /// the bus in between.
    async fn follow_holders(&mut self) -> Result<(), Error> {
        for sender in self.held.senders() {
            if let Ok(name) = OwnedBusName::try_from(sender.as_str()) {
                self.owners.follow_name(name).await.map_err(Error::Names)?;
            }
            if self.owners.owner(&sender).is_none() {
                self.left(&sender);
            }
        }
        Ok(())
    }

    /// Requests the name again when no program owns it and the service doesn't: the program that
    /// held it left. It is still requested without replacing and without queueing.
    async fn take_name_if_free(&mut self) -> Result<(), Error> {
        if self.serving || self.owners.owner(NAME).is_some() {
            return Ok(());
        }
        let reply = self
            .connection
            .request_name_with_flags(NAME, RequestNameFlags::DO_NOT_QUEUE)
            .await;
        match reply {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                self.serving = true;
                info!("serving org.freedesktop.ScreenSaver");
            }
            Err(zbus::Error::NameTaken) | Ok(_) => {
                debug!("org.freedesktop.ScreenSaver was taken again");
            }
            Err(error) => return Err(Error::RequestName(Box::new(error))),
        }
        Ok(())
    }

    /// Holds an inhibitor for `sender` and follows its name, so that it ends with the sender.
    /// `None` when there are too many, or the sender has left the bus already.
    async fn inhibit(
        &mut self,
        sender: &str,
        application: &str,
        reason: &str,
    ) -> Result<Option<u32>, Error> {
        let Ok(name) = OwnedBusName::try_from(sender) else {
            return Ok(None);
        };
        self.owners.follow_name(name).await.map_err(Error::Names)?;
        let cookie = self
            .owners
            .owner(sender)
            .and_then(|_present| self.held.inhibit(sender, application, reason));
        self.unfollow_unless_held(sender);
        Ok(cookie)
    }

    /// Stops following `sender` when it holds nothing: no change of its owner would matter.
    fn unfollow_unless_held(&mut self, sender: &str) {
        if !self.held.holds(sender)
            && let Ok(name) = BusName::try_from(sender)
        {
            self.owners.unfollow_name(&name);
        }
    }

    /// The owner of `name` is gone: so are its inhibitors.
    fn left(&mut self, name: &str) {
        if let Ok(bus_name) = BusName::try_from(name) {
            self.owners.unfollow_name(&bus_name);
        }
        if self.held.release_all(name) {
            debug!(name, "a client left the bus holding inhibitors");
        }
    }

    /// Reads the session's `LockedHint` and tells the clients if it changed.
    async fn read_hint(&mut self) {
        let Some(hint) = &self.hint else { return };
        match hint.get().await {
            Ok(locked) => self.set_locked(locked).await,
            Err(error) => {
                warn!(
                    error = error_chain(error.as_ref()),
                    "reading logind's LockedHint; GetActive answers false"
                );
                self.set_locked(false).await;
            }
        }
    }

    /// Answers `GetActive` with `locked` from now on, and sends `ActiveChanged` on both paths if
    /// that is news.
    async fn set_locked(&self, locked: bool) {
        if self.locked.swap(locked, Ordering::Relaxed) == locked {
            return;
        }
        debug!(locked, "ActiveChanged");
        for path in PATHS {
            let sent = self
                .connection
                .emit_signal(None::<BusName<'_>>, path, NAME, "ActiveChanged", &locked)
                .await;
            if let Err(error) = sent {
                warn!(
                    error = &error as &dyn std::error::Error,
                    path, "sending ActiveChanged"
                );
            }
        }
    }
}

/// The id of the bus `bus` is on.
async fn bus_id(bus: &Bus) -> Result<String, Error> {
    let proxy = fdo::DBusProxy::new(bus.connection())
        .await
        .map_err(|source| Error::BusId(Box::new(source)))?;
    let id = proxy
        .get_id()
        .await
        .map_err(|source| Error::BusId(Box::new(source)))?;
    Ok(id.to_string())
}

/// Connects to the system bus, or logs why the service goes without logind: its idle blocks and
/// the session's `LockedHint` each work without the other.
async fn connect_system(address: &str) -> Option<Bus> {
    match Bus::connect(address).await {
        Ok(bus) => Some(bus),
        Err(error) => {
            warn!(
                error = &error as &dyn std::error::Error,
                "logind can't be asked; only org.freedesktop.ScreenSaver counts"
            );
            None
        }
    }
}

async fn follow_hint(bus: &Bus) -> Option<LockedHint> {
    match LockedHint::follow(bus).await {
        Ok(hint) => Some(hint),
        Err(error) => {
            warn!(
                error = error_chain(error.as_ref()),
                "logind's session can't be followed; GetActive answers false"
            );
            None
        }
    }
}

/// Who owns the name now, for the log and the error: the unique name and, when the bus says, the
/// process.
async fn describe_owner(connection: &zbus::Connection) -> String {
    let Ok(bus) = fdo::DBusProxy::new(connection).await else {
        return "another program".to_owned();
    };
    let Ok(name) = BusName::try_from(NAME) else {
        return "another program".to_owned();
    };
    let Ok(owner) = bus.get_name_owner(name).await else {
        return "another program".to_owned();
    };
    let process = bus
        .get_connection_unix_process_id(BusName::from(owner.clone()))
        .await;
    match process {
        Ok(pid) => format!("{owner} (process {pid})"),
        Err(_unknown) => owner.to_string(),
    }
}



#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::actor::{Actor as _, Demand};
    use atria_core::definition::{Demanded, Service as _, check_generated};
    use atria_headless_fakes::logind::Logind;
    use atria_test_support::PrivateBus;
    use tokio::sync::oneshot;

    use super::*;
    use crate::server::Request;

    const USER: u32 = 1000;

    fn config(session: &PrivateBus, system: &PrivateBus) -> InhibitConfig {
        InhibitConfig::new(Backends {
            session_bus: session.address.clone(),
            system_bus: system.address.clone(),
            uid: USER,
            compositor: None,
        })
    }

    fn serving() -> DemandOf<Inhibit> {
        Demand::default().place(IdleInhibitorServer)
    }

    async fn started(config: &InhibitConfig) -> (Inhibit, Ctx<Inhibit>) {
        let mut ctx = Ctx::detached();
        let mut inhibit = Inhibit::start(config, &mut ctx).await.unwrap();
        ctx.set_demand(serving());
        inhibit.serve(&mut ctx).await.unwrap();
        (inhibit, ctx)
    }

    async fn client(bus: &PrivateBus) -> zbus::Connection {
        zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap()
    }

    fn sender(client: &zbus::Connection) -> String {
        client.unique_name().unwrap().to_string()
    }

    async fn inhibit_for(
        inhibit: &mut Inhibit,
        ctx: &mut Ctx<Inhibit>,
        sender: &str,
        application: &str,
    ) -> Option<u32> {
        let (cookie, answer) = oneshot::channel();
        let request = Request::Inhibit {
            sender: sender.to_owned(),
            application: application.to_owned(),
            reason: "playing".to_owned(),
            cookie,
        };
        inhibit.request(Some(request), ctx).await.unwrap();
        answer.await.unwrap()
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Inhibit::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_read_of_either_property_asks_for_logind() {
        let definition = Inhibit::definition();
        for property in [IdleView::INHIBITED, IdleView::INHIBITORS] {
            let mut demanded = Demanded::default();
            demanded.read(property);
            let demand = definition.demand(&demanded, &mut |_| {});
            assert!(demand.reads(property));
        }
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default()
        );
    }

    #[tokio::test]
    async fn work_for_is_a_table_of_demand_and_state() {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let (logind, _writes) = Logind::start(&system.address, Logind::permissive())
            .await
            .unwrap();
        let mut ctx = Ctx::detached();
        let mut inhibit = Inhibit::start(&config(&session, &system), &mut ctx)
            .await
            .unwrap();

        assert!(
            inhibit.work_for(&Demand::default()).described().is_empty(),
            "nothing runs at rest"
        );
        let server = "server[()](held, ())".to_owned();
        let logind_held = "logind[()](held, ())".to_owned();
        assert_eq!(
            inhibit.work_for(&serving()).described(),
            [server.clone()]
        );
        for property in [IdleView::INHIBITED, IdleView::INHIBITORS] {
            assert_eq!(
                inhibit.work_for(&Demand::default().read(property)).described(),
                [logind_held.clone()]
            );
        }
        // a timeout asked about reads logind too: idle-for is false while it blocks
        let asked = Demand::default().query(IdleFor {
            timeout: Duration::from_secs(5),
        });
        assert_eq!(inhibit.work_for(&asked).described(), [logind_held.clone()]);
        let zero = Demand::default().query(IdleFor {
            timeout: Duration::ZERO,
        });
        assert!(inhibit.work_for(&zero).described().is_empty());

        // once served and followed, their streams are polled
        ctx.set_demand(serving());
        inhibit.serve(&mut ctx).await.unwrap();
        inhibit.follow_logind(&mut ctx).await;
        let both = serving().read(IdleView::INHIBITORS);
        assert_eq!(
            inhibit.work_for(&both).described(),
            [
                server,
                "requests".to_owned(),
                "owners".to_owned(),
                "hint".to_owned(),
                logind_held,
                "logind-changes".to_owned(),
            ]
        );
        inhibit.drop_logind(&mut ctx);
        drop(logind);
    }

    #[tokio::test]
    async fn without_logind_there_is_no_hint_to_follow() {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let (inhibit, _ctx) = started(&config(&session, &system)).await;
        assert_eq!(
            inhibit.work_for(&serving()).described(),
            ["server[()](held, ())", "requests", "owners"]
        );
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_its_answer_is_the_cookie() {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let (mut inhibit, mut ctx) = started(&config(&session, &system)).await;
        let player = client(&session).await;

        let cookie = inhibit_for(&mut inhibit, &mut ctx, &sender(&player), "mpv").await;
        assert!(cookie.is_some_and(|cookie| cookie != 0));
        assert_eq!(ctx.published().inhibitors.len(), 1);
        assert_eq!(ctx.published().inhibitors[0].application, "mpv");

        // a sender that isn't on the bus has no inhibitor
        assert_eq!(
            inhibit_for(&mut inhibit, &mut ctx, ":1.9999", "ghost").await,
            None
        );
        assert_eq!(ctx.published().inhibitors.len(), 1);
    }

    /// `idle-for` is false while anything inhibits, however long the compositor says it has been
    /// idle, and for a timeout of 0.
    #[test]
    fn idle_for_is_false_while_inhibited() {
        let five = Duration::from_secs(5);
        let idle = BTreeSet::from([five]);
        assert!(is_idle(false, five, &idle));
        assert!(!is_idle(true, five, &idle));
        assert!(!is_idle(false, Duration::from_secs(6), &idle));
        assert!(!is_idle(false, Duration::ZERO, &BTreeSet::from([Duration::ZERO])));
    }

    /// What clients hold is kept for the next run while the element is placed, and forgotten when
    /// it goes, since the clients can't end it any more: a stop that names the placement is a
    /// run ending.
    #[tokio::test]
    async fn what_clients_hold_is_forgotten_only_when_the_element_goes() {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let config = config(&session, &system);
        let (mut inhibit, mut ctx) = started(&config).await;
        let player = client(&session).await;
        inhibit_for(&mut inhibit, &mut ctx, &sender(&player), "mpv").await;

        // the run ends while the element is placed: the demand still names it in the stop
        assert!(ctx.demand().placed::<IdleInhibitorServer>().is_some());
        inhibit.unserve(&mut ctx).await;
        assert!(ctx.published().inhibitors.is_empty());
        let (mut inhibit, mut ctx) = started(&config).await;
        assert_eq!(ctx.published().inhibitors.len(), 1);

        // the element goes
        ctx.set_demand(Demand::default());
        inhibit.unserve(&mut ctx).await;
        let (_inhibit, ctx) = started(&config).await;
        assert!(ctx.published().inhibitors.is_empty());
    }

    /// Unique names are unique only within one bus: what clients held on another bus belongs to
    /// nobody here, even if a connection here has the name of one of the holders.
    #[tokio::test]
    async fn what_was_held_on_another_bus_is_dropped_and_on_the_same_bus_it_stays() {
        let (first, second, system) = (
            PrivateBus::start(),
            PrivateBus::start(),
            PrivateBus::start(),
        );
        let config = config(&first, &system);
        let (mut inhibit, mut ctx) = started(&config).await;
        let player = client(&first).await;
        inhibit_for(&mut inhibit, &mut ctx, &sender(&player), "mpv").await;
        // the run ends with its calls, which hold the serving connection
        drop((inhibit, ctx));

        // the next run is on the same bus: the holder is still there
        let (inhibit, ctx) = started(&config).await;
        assert_eq!(ctx.published().inhibitors.len(), 1);
        drop((inhibit, ctx));

        // a bus that gives a connection the holder's name
        let on_second = InhibitConfig {
            backends: Backends {
                session_bus: second.address.clone(),
                ..config.backends.clone()
            },
            kept: Arc::clone(&config.kept),
        };
        let mut impostors = Vec::new();
        while impostors.last().map(sender) != Some(sender(&player)) {
            impostors.push(client(&second).await);
        }
        let (_inhibit, ctx) = started(&on_second).await;
        assert_eq!(ctx.published().inhibitors, Vec::<Inhibitor>::new());
    }
}
