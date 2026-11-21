//! The [`Inhibit`] service, an actor: who keeps the session from idling. It serves
//! `org.freedesktop.ScreenSaver` while it runs, follows the session's `LockedHint` for the
//! clients that ask for it, and reads logind's idle blocks only while a counting window reads
//! what they feed.
//!
//! **What holds the actor up:** the start, and the reads of logind that follow a window's first
//! read of the inhibitors; each call is bounded by the 5 s timeout. Calls of clients are answered
//! one at a time, in the order they come, and the actor's own waits are on a second connection,
//! so a client that sends many calls at once never keeps the actor from reading replies.

use std::collections::BTreeSet;
use std::mem;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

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
use crate::server::{NAME, PATHS, Request, Server};
use crate::state::{InhibitState, InhibitView, Inhibitor};

/// How many calls wait for the actor; the handlers wait when it's full.
const REQUEST_QUEUE: usize = 16;

/// Where the service finds its buses and who it is. Explicit, so that a test can't reach the real
/// ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the session bus, where `org.freedesktop.ScreenSaver` is served.
    pub session_bus: String,
    /// The D-Bus address of the system bus, where logind's idle blocks are read.
    pub system_bus: String,
    /// The user id of the account the shell runs as: logind's idle blocks of this account, of
    /// root and of the system's services count, those of other accounts don't.
    pub uid: u32,
}

impl Backends {
    /// The machine's own: the buses at `$DBUS_SESSION_BUS_ADDRESS` and `$DBUS_SYSTEM_BUS_ADDRESS`,
    /// or their standard addresses, and this process's user.
    #[must_use]
    pub fn system() -> Self {
        Self {
            session_bus: atria_dbus::session_bus_address(),
            system_bus: atria_dbus::system_bus_address(),
            uid: rustix::process::getuid().as_raw(),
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

/// The idle inhibition service. A run owns `org.freedesktop.ScreenSaver` on the session bus
/// without replacing anyone (while another program owns it the run goes on without serving, and
/// takes the name when that program leaves), keeps one inhibitor per `Inhibit` call until its
/// `UnInhibit` or until its sender leaves the bus, and, while a window reads the inhibitors,
/// follows logind's `BlockInhibited` for `idle`. Fails with:
///
/// - [`Error::Connect`], [`Error::RequestName`], [`Error::Names`], [`Error::BusId`],
///   [`Error::Disconnected`]: [`Recovery::Retry`](atria_core::Recovery).
///
/// A logind that can't be reached isn't an error: the service goes on without its locks.
#[derive(Debug)]
pub struct Inhibit {
    connection: zbus::Connection,
    requests: mpsc::Receiver<Request>,
    /// Who owns the unique name of each client that holds an inhibitor.
    owners: Owners,
    /// Given back to `kept` when the run ends, however it ends.
    held: HeldSet,
    bus_id: String,
    kept: Arc<Mutex<Kept>>,
    uid: u32,
    /// The system bus, `None` when it can't be reached.
    system: Option<Bus>,
    /// Follows logind's idle blocks while a window reads them.
    logind: Option<Logind>,
    logind_rows: Vec<Inhibitor>,
    hint: Option<LockedHint>,
    /// Whether this run owns `org.freedesktop.ScreenSaver`, so the programs' calls reach it.
    serving: bool,
    /// What `GetActive` answers; `ActiveChanged` is sent when it changes.
    locked: Arc<AtomicBool>,
}

impl Drop for Inhibit {
    fn drop(&mut self) {
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Kept {
            held: mem::take(&mut self.held),
            bus_id: Some(mem::take(&mut self.bus_id)),
        };
    }
}

#[service(state = InhibitState, view = InhibitView)]
impl Inhibit {
    async fn start(config: &InhibitConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let backends = &config.backends;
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
            let mut kept = config.kept.lock().unwrap_or_else(PoisonError::into_inner);
            let mut held = mem::take(&mut kept.held);
            if kept.bus_id.as_ref().is_some_and(|before| *before != bus_id) {
                held.forget_all();
            }
            held
        };
        let system = connect_system(&backends.system_bus).await;
        let hint = match &system {
            Some(bus) => follow_hint(bus).await,
            None => None,
        };
        let mut inhibit = Self {
            owners: Owners::follow(&watch, &[Name::Exact(NAME)])
                .await
                .map_err(Error::Names)?,
            serving,
            connection: connection.clone(),
            requests,
            held,
            bus_id,
            kept: Arc::clone(&config.kept),
            uid: backends.uid,
            system,
            logind: None,
            logind_rows: Vec::new(),
            hint,
            locked,
        };
        inhibit.follow_holders().await?;
        inhibit.read_hint().await;
        // the owner may have left between the request and the subscription
        inhibit.take_name_if_free().await?;
        inhibit.publish(ctx);
        ctx.spawn(async move { connection.closed().await }, Self::disconnected);
        if inhibit.serving {
            info!("serving org.freedesktop.ScreenSaver");
        }
        Ok(inhibit)
    }

    /// The clients' calls and the owners of their names, always; the session's `LockedHint`
    /// while logind has one, for the clients that ask `GetActive` or listen to `ActiveChanged`
    /// (no window reads it); logind's idle blocks while a window reads the inhibitors.
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.stream("requests", |inhibit| &mut inhibit.requests, Self::request)
            .stream("owners", |inhibit| &mut inhibit.owners, Self::owner_moved);
        if self.hint.is_some() {
            work.source(
                "hint",
                |inhibit: &mut Self, cx: &mut Context<'_>| {
                    inhibit
                        .hint
                        .as_mut()
                        .map_or(Poll::Pending, |hint| hint.poll_changed(cx))
                },
                Self::hint_moved,
            );
        }
        if demand.reads(InhibitView::INHIBITED) || demand.reads(InhibitView::INHIBITORS) {
            work.held("logind", Self::follow_logind, Self::drop_logind);
            if self.logind.is_some() {
                work.source(
                    "logind-changes",
                    |inhibit: &mut Self, cx: &mut Context<'_>| {
                        inhibit
                            .logind
                            .as_mut()
                            .map_or(Poll::Pending, |logind| logind.poll_changed(cx))
                    },
                    Self::logind_moved,
                );
            }
        }
        work
    }
}

impl Inhibit {
    /// The serving connection closed: the run ends and a new one serves a new connection.
    fn disconnected(&mut self, (): (), _ctx: &mut Ctx<Self>) -> Result<(), Error> {
        Err(Error::Disconnected)
    }

    async fn request(&mut self, request: Request, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        match request {
            Request::Inhibit {
                sender,
                application,
                reason,
                cookie,
            } => {
                let cookie_for = self.inhibit(&sender, &application, &reason).await?;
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
                let found = self.held.release(&sender, cookie);
                debug!(sender, cookie, found, "UnInhibit");
                self.unfollow_unless_held(&sender);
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
        for name in names {
            if name == NAME {
                self.take_name_if_free().await?;
            } else if self.owners.owner(&name).is_none() {
                self.left(&name);
            }
        }
        self.publish(ctx);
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

    /// Starts following logind's idle blocks and reads them.
    async fn follow_logind(&mut self, ctx: &mut Ctx<Self>) {
        let Some(system) = &self.system else { return };
        match Logind::connect(system).await {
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
        match logind.blocking(self.uid).await {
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

    async fn hint_moved(
        &mut self,
        changed: Result<(), Source>,
        _ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        match changed {
            Ok(()) => self.read_hint().await,
            Err(error) => {
                warn!(
                    error = error_chain(error.as_ref()),
                    "logind is gone; GetActive answers false"
                );
                self.hint = None;
                self.set_locked(false).await;
            }
        }
        Ok(())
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

    fn publish(&self, ctx: &mut Ctx<Self>) {
        let inhibitors = self
            .held
            .rows()
            .chain(self.logind_rows.iter().cloned())
            .collect();
        ctx.publish(InhibitState {
            serving: self.serving,
            inhibitors,
        });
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

    const USER: u32 = 1000;

    fn config(session: &PrivateBus, system: &PrivateBus) -> InhibitConfig {
        InhibitConfig::new(Backends {
            session_bus: session.address.clone(),
            system_bus: system.address.clone(),
            uid: USER,
        })
    }

    async fn started(config: &InhibitConfig) -> (Inhibit, Ctx<Inhibit>) {
        let mut ctx = Ctx::detached();
        let inhibit = Inhibit::start(config, &mut ctx).await.unwrap();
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
        inhibit.request(request, ctx).await.unwrap();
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
        for property in [InhibitView::INHIBITED, InhibitView::INHIBITORS] {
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
        let (mut inhibit, mut ctx) = started(&config(&session, &system)).await;
        let reading = |property| Demand::default().read(property);

        let always = ["requests", "owners", "hint"];
        assert_eq!(inhibit.work_for(&Demand::default()).described(), always);
        for property in [InhibitView::INHIBITED, InhibitView::INHIBITORS] {
            let mut expected = always.map(str::to_owned).to_vec();
            expected.push("logind[()](held, ())".to_owned());
            assert_eq!(inhibit.work_for(&reading(property)).described(), expected);
        }

        // the changes of logind's idle blocks are followed once the held start has run
        inhibit.follow_logind(&mut ctx).await;
        let mut expected = always.map(str::to_owned).to_vec();
        expected.extend([
            "logind[()](held, ())".to_owned(),
            "logind-changes".to_owned(),
        ]);
        assert_eq!(
            inhibit
                .work_for(&reading(InhibitView::INHIBITORS))
                .described(),
            expected
        );
        inhibit.drop_logind(&mut ctx);
        assert_eq!(inhibit.work_for(&Demand::default()).described(), always);
        drop(logind);
    }

    #[tokio::test]
    async fn without_logind_only_the_clients_are_followed() {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let (inhibit, _ctx) = started(&config(&session, &system)).await;
        assert_eq!(
            inhibit.work_for(&Demand::default()).described(),
            ["requests", "owners"]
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
