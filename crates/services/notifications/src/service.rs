//! The [`Notifications`] service: the notifications the server keeps and do-not-disturb. It
//! serves `org.freedesktop.Notifications` only while a `Logic` window places
//! [`NotificationServer`], follows the banners' deadlines, and who owns the name.
//!
//! **What holds the actor up:** the settings and the lease files, read at the start and written on
//! the blocking pool after a change; the start of the server, which connects to the bus and
//! requests the name (each call bounded by the 5 s timeout); and the signals it emits, which only
//! write to the socket. Calls of applications are answered one at a time, in the order they come,
//! and the credential lookups go over a second connection, so a client that sends many calls at
//! once never keeps the actor from reading replies.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::error_chain;
use atria_dbus::Bus;
use atria_lease::{Lease, Store as LeaseStore};
use futures_core::Stream as _;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::{debug, info, warn};
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::names::{BusName, MemberName};
use zbus::object_server::SignalEmitter;
use zbus::{Connection, MatchRule, Message, MessageStream};

use crate::Error;
use crate::hints::Incoming;
use crate::server::{NAME, PATH, Request, Server};
use crate::settings::{self, SettingsFile};
use crate::state::NotificationsState;
use crate::store::{BannerRules, Outgoing, Signal, Store};
use crate::view::{
    Dismiss, DismissAll, DismissGroup, Invoke, LeaseDoNotDisturb, MarkSeen, NotificationHold,
    NotificationLinger, NotificationServer, NotificationsView, Notify, ReleaseDoNotDisturb, Reply,
    SetDoNotDisturb,
};

/// Calls from applications: a few at a time.
const REQUEST_QUEUE: usize = 16;
/// How long the log line about another server waits to name it.
const OWNER_LOOKUP: Duration = Duration::from_secs(1);
const BUS: &str = "org.freedesktop.DBus";

/// Where the service finds its bus and keeps its settings. Explicit, so that a test can't reach
/// the real ones.
#[derive(Debug, Clone)]
pub struct NotificationsConfig {
    bus: String,
    settings: Option<PathBuf>,
    /// Where `/proc` is, which tells a sandboxed sender from another.
    proc: PathBuf,
}

impl NotificationsConfig {
    /// The config for the bus at `bus`, a D-Bus address (usually
    /// [`atria_dbus::session_bus_address`]), keeping do-not-disturb and the next id in the file
    /// `settings` and the lease next to it. `None` keeps them for this process only.
    #[must_use]
    pub fn new(bus: String, settings: Option<PathBuf>) -> Self {
        Self {
            bus,
            settings,
            proc: PathBuf::from("/proc"),
        }
    }

    /// The machine's own: the session bus and [`default_settings`](Self::default_settings).
    #[must_use]
    pub fn system() -> Self {
        Self::new(atria_dbus::session_bus_address(), Self::default_settings())
    }

    /// Looks for senders' roots below `proc` instead of `/proc`: tests make a sender look
    /// sandboxed with a directory of their own.
    #[doc(hidden)]
    #[must_use]
    pub fn with_proc(mut self, proc: PathBuf) -> Self {
        self.proc = proc;
        self
    }

    /// The settings file's usual place, `$XDG_STATE_HOME/atria/notifications.json`, with
    /// `$XDG_STATE_HOME` defaulting to `$HOME/.local/state`.
    ///
    /// `None` when neither variable is set to an absolute path.
    #[must_use]
    pub fn default_settings() -> Option<PathBuf> {
        settings::default_path(|name| std::env::var_os(name))
    }
}

/// The notifications service.
///
/// It keeps the notifications, which only this process holds, and do-not-disturb and the next id
/// in the settings file. While a `Logic` window places [`NotificationServer`] it serves
/// `org.freedesktop.Notifications` (Desktop Notifications Specification 1.2, with the inline-reply
/// extension) and requests the name, queueing for it and allowing replacement: while another
/// server owns it, [`NotificationsState::serving`] is `false` and the service takes over once that
/// server leaves.
///
/// Fails with:
///
/// - [`Error::Connect`], [`Error::RequestName`], [`Error::Disconnected`], [`Error::Emit`]:
///   [`Recovery::Retry`](atria_core::Recovery), such as a bus that can't be reached or closes the
///   connection. The history starts empty after a retry.
///
/// A settings file that can't be read or written is logged; it doesn't end the run.
#[derive(Debug)]
pub struct Notifications {
    bus: String,
    settings: Option<PathBuf>,
    proc: PathBuf,
    store: Store,
    lease_store: Option<LeaseStore>,
    lease: Option<Lease<bool>>,
    requests: mpsc::Receiver<Request>,
    requests_sender: mpsc::Sender<Request>,
    /// The connection that serves the name, while a [`NotificationServer`] is placed.
    served: Option<Served>,
    /// Numbers the served connections, so that the end of an old one isn't taken for the end of
    /// the current one.
    serial: u64,
}

/// A served connection and what follows it.
struct Served {
    connection: Connection,
    emitter: SignalEmitter<'static>,
    names: MessageStream,
    serial: u64,
    /// Whether this connection owns the name.
    owns: bool,
}

impl std::fmt::Debug for Served {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Served")
            .field("serial", &self.serial)
            .field("owns", &self.owns)
            .finish_non_exhaustive()
    }
}

impl Service for Notifications {
    const NAME: &'static str = "notifications";
    type Config = NotificationsConfig;
    type State = NotificationsState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<NotificationsView>()
            .action(Self::dismiss)
            .action(Self::dismiss_all)
            .action(Self::dismiss_group)
            .action(Self::notify)
            .action(Self::invoke)
            .action(Self::reply)
            .action(Self::mark_seen)
            .action(Self::set_do_not_disturb)
            .action(Self::lease_do_not_disturb)
            .action(Self::release_do_not_disturb)
            .activity::<NotificationServer>()
            .activity::<NotificationHold>()
            .activity::<NotificationLinger>();
    }

    async fn start(config: &NotificationsConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let file = match &config.settings {
            Some(path) => settings::load(path).await,
            None => SettingsFile::default(),
        };
        let lease_store = config
            .settings
            .as_deref()
            .and_then(Path::parent)
            .map(|dir| LeaseStore::new(&dir.join("leases"), "do-not-disturb"));
        let lease = match &lease_store {
            Some(lease_store) => lease_store.load().await,
            None => None,
        };
        let (requests_sender, requests) = mpsc::channel(REQUEST_QUEUE);
        let mut notifications = Self {
            bus: config.bus.clone(),
            settings: config.settings.clone(),
            proc: config.proc.clone(),
            store: Store::from_settings(&file),
            lease_store,
            lease,
            requests,
            requests_sender,
            served: None,
            serial: 0,
        };
        // before the first call: the ids of this run are reserved on disk before one is handed out
        notifications.reserved().await;
        notifications.settle_lease().await;
        notifications.publish(ctx);
        Ok(notifications)
    }

    /// The deadlines of the banners and the lease's end, always; while a server is placed, the
    /// applications' calls and, once it is served, the bus's news about the name; while a hold or
    /// a linger is placed, what it asks.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.at("deadline", self.store.next_deadline(), Self::due)
            .at_wall(
                "lease",
                self.lease.as_ref().and_then(Lease::ends_at),
                Self::lease_due,
            );
        if let Some(server) = needs.placed::<NotificationServer>() {
            work.hold("server", Self::serve, Self::unserve);
            work.hold_with("banner-rules", server.clone(), Self::rules, Self::unrule);
            if self.served.is_some() {
                work.events("requests", |this| &mut this.requests, Self::request)
                    .poll("name", Self::poll_name, Self::name_moved);
            }
        }
        if needs.placed::<NotificationHold>().is_some() {
            work.hold("hold", Self::hold, Self::release);
        }
        if let Some(linger) = needs.placed::<NotificationLinger>() {
            work.hold_with("linger", linger.clone(), Self::linger, Self::unlinger);
        }
        work
    }
}

impl Notifications {
    async fn dismiss(
        &mut self,
        Dismiss {
            notification_id: id,
        }: Dismiss,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        debug!(%id, "dismissing");
        let signals = self.store.dismiss(id, Instant::now());
        self.changed(signals, ctx).await
    }

    async fn dismiss_all(&mut self, _: DismissAll, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        debug!("dismissing all");
        let signals = self.store.dismiss_all(Instant::now());
        self.changed(signals, ctx).await
    }

    async fn dismiss_group(
        &mut self,
        DismissGroup {
            notification_id: id,
        }: DismissGroup,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        debug!(%id, "dismissing a notification's group");
        let signals = self.store.dismiss_group(id, Instant::now());
        self.changed(signals, ctx).await
    }

    async fn notify(
        &mut self,
        Notify {
            summary,
            body,
            icon,
            urgency,
        }: Notify,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let id = self.store.notify(
            Incoming::own(summary, body, &icon, urgency),
            Instant::now(),
            SystemTime::now(),
        );
        debug!(%id, "posting a notification of the shell's own");
        self.reserved().await;
        let overflow = self.store.trim_open(None, Instant::now());
        self.changed(overflow, ctx).await
    }

    async fn invoke(
        &mut self,
        Invoke {
            notification_id: id,
            action_id,
            token,
        }: Invoke,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        debug!(%id, action = action_id, "invoking an action");
        let signals = self.store.invoke(id, &action_id, token, Instant::now());
        self.changed(signals, ctx).await
    }

    async fn reply(
        &mut self,
        Reply {
            notification_id: id,
            text,
        }: Reply,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        // without the reply's text: what the user writes stays out of the journal
        debug!(%id, "replying");
        let signals = self.store.reply(id, text, Instant::now());
        self.changed(signals, ctx).await
    }

    fn mark_seen(&mut self, _: MarkSeen, ctx: &mut Ctx<Self>) {
        debug!("marking banners seen");
        self.store.mark_seen(Instant::now());
        self.publish(ctx);
    }

    async fn set_do_not_disturb(
        &mut self,
        SetDoNotDisturb { enabled }: SetDoNotDisturb,
        ctx: &mut Ctx<Self>,
    ) {
        debug!(enabled, "do-not-disturb");
        self.store.set_do_not_disturb(enabled, Instant::now());
        self.save_settings().await;
        if self.lease.take().is_some() {
            debug!("do-not-disturb was set: the lease ends");
            self.save_lease().await;
        }
        self.publish(ctx);
    }

    async fn lease_do_not_disturb(
        &mut self,
        LeaseDoNotDisturb { enabled, duration }: LeaseDoNotDisturb,
        ctx: &mut Ctx<Self>,
    ) {
        let duration = (!duration.is_zero()).then_some(duration);
        debug!(enabled, ?duration, "leasing do-not-disturb");
        let current = self.store.do_not_disturb();
        let ends_at = atria_lease::ends_at(SystemTime::now(), duration);
        self.lease = Some(Lease::take(self.lease.take(), &current, enabled, ends_at));
        self.store.set_do_not_disturb(enabled, Instant::now());
        // together with the lease: a crash between the two would end the lease as a change by
        // someone else
        self.save_settings().await;
        self.save_lease().await;
        self.publish(ctx);
    }

    async fn release_do_not_disturb(&mut self, _: ReleaseDoNotDisturb, ctx: &mut Ctx<Self>) {
        debug!("releasing the do-not-disturb lease");
        self.end_lease().await;
        self.publish(ctx);
    }

    /// Serves the interface, requests the name and follows who owns it.
    async fn serve(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let connect_failed = |source: zbus::Error| Error::Connect {
            address: self.bus.clone(),
            source: Box::new(source),
        };
        let server = Server::new(
            self.requests_sender.clone(),
            self.proc.clone(),
            self.bus.clone(),
        );
        let connection = Bus::serving(self.bus.as_str())
            .serve_at(PATH, server)
            .build()
            .await
            .map_err(connect_failed)?;
        let emitter = SignalEmitter::new(&connection, PATH).map_err(request_failed)?;
        // before the request, so no change of owner in between is missed
        let names = name_signals(&connection).await?;
        let reply = connection
            .request_name_with_flags(NAME, RequestNameFlags::ALLOW_REPLACEMENT)
            .await
            .map_err(request_failed)?;
        let owns = matches!(
            reply,
            RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner
        );
        log_ownership(&connection, owns).await;
        self.serial += 1;
        let serial = self.serial;
        let closing = connection.clone();
        ctx.spawn(
            async move {
                closing.closed().await;
                serial
            },
            Self::disconnected,
        );
        self.served = Some(Served {
            connection,
            emitter,
            names,
            serial,
            owns,
        });
        self.publish(ctx);
        Ok(())
    }

    /// No server is placed: the connection closes at once, so a placement later doesn't queue
    /// behind it for the name. Calls that wait for the actor go unanswered with it.
    async fn unserve(&mut self, ctx: &mut Ctx<Self>) {
        let Some(served) = self.served.take() else {
            return;
        };
        if let Err(error) = served.connection.close().await {
            debug!(error = error_chain(&error), "closing the bus connection");
        }
        while self.requests.try_recv().is_ok() {}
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

    fn poll_name(&mut self, cx: &mut Context<'_>) -> Poll<Option<zbus::Result<Message>>> {
        match self.served.as_mut() {
            Some(served) => Pin::new(&mut served.names).poll_next(cx),
            None => Poll::Pending,
        }
    }

    /// The bus says this connection acquired or lost the name.
    async fn name_moved(
        &mut self,
        message: Option<zbus::Result<Message>>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let message = match message {
            None => return Err(Error::Disconnected),
            Some(Err(error)) => {
                debug!(
                    error = error_chain(&error),
                    "a message about the name didn't read"
                );
                return Ok(());
            }
            Some(Ok(message)) => message,
        };
        let header = message.header();
        let owns = match header.member().map(MemberName::as_str) {
            Some("NameAcquired") => true,
            Some("NameLost") => false,
            _ => return Ok(()),
        };
        let Some(served) = self.served.as_mut() else {
            return Ok(());
        };
        if served.owns != owns {
            served.owns = owns;
            let connection = served.connection.clone();
            log_ownership(&connection, owns).await;
            self.publish(ctx);
        }
        Ok(())
    }

    async fn request(&mut self, request: Request, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        match request {
            Request::Notify { incoming, id } => {
                let app = incoming.app_name.clone();
                let sender = incoming.sender.clone();
                let assigned = self
                    .store
                    .notify(*incoming, Instant::now(), SystemTime::now());
                debug!(id = %assigned, app, "notification");
                self.reserved().await;
                let overflow = self.store.trim_open(sender.as_deref(), Instant::now());
                self.changed(overflow, ctx).await?;
                if id.send(assigned).is_err() {
                    debug!(id = %assigned, "the caller left before its notification's id came");
                }
            }
            Request::Close { id, sender, known } => {
                debug!(%id, "closing on the application's request");
                let signals = self.store.close(id, sender.as_deref(), Instant::now());
                let found = signals.is_some();
                self.changed(signals.unwrap_or_default(), ctx).await?;
                if known.send(found).is_err() {
                    debug!(%id, "the caller left before the answer");
                }
            }
        }
        Ok(())
    }

    /// A deadline of the banners came: banners end, transient notifications close, rows that
    /// lingered long enough go.
    async fn due(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let signals = self.store.expire(Instant::now());
        self.changed(signals, ctx).await
    }

    /// The lease's end has come.
    async fn lease_due(&mut self, ctx: &mut Ctx<Self>) {
        self.settle_lease().await;
        self.publish(ctx);
    }

    /// A shown window holds the banners: no deadline runs.
    fn hold(&mut self, _ctx: &mut Ctx<Self>) {
        self.store.set_held(true, Instant::now());
    }

    /// No window holds them: each banner gets the time it had left.
    fn release(&mut self, _ctx: &mut Ctx<Self>) {
        self.store.set_held(false, Instant::now());
    }

    /// A server is placed or changed: banners take its timeouts and limit.
    fn rules(&mut self, server: &NotificationServer, ctx: &mut Ctx<Self>) {
        debug!(?server, "banner rules");
        self.store.set_rules(
            BannerRules {
                low: server.low_timeout,
                normal: server.normal_timeout,
                max: usize::try_from(server.max_banners).unwrap_or_default(),
            },
            Instant::now(),
        );
        self.publish(ctx);
    }

    fn unrule(&mut self, ctx: &mut Ctx<Self>) {
        self.store.set_rules(BannerRules::default(), Instant::now());
        self.publish(ctx);
    }

    /// A linger is placed or changed: rows that leave from now on stay for it.
    fn linger(&mut self, linger: &NotificationLinger, _ctx: &mut Ctx<Self>) {
        debug!(linger = ?linger.duration, "banner linger");
        self.store.set_linger(linger.duration);
    }

    fn unlinger(&mut self, _ctx: &mut Ctx<Self>) {
        self.store.set_linger(Duration::ZERO);
    }

    /// Saves the ids of a block that was just reserved, before any of them is handed out.
    async fn reserved(&mut self) {
        if self.store.take_reservation() {
            self.save_settings().await;
        }
    }

    async fn save_settings(&self) {
        if let Some(path) = &self.settings {
            settings::save(path, self.store.to_settings()).await;
        }
    }

    async fn save_lease(&self) {
        if let Some(store) = &self.lease_store {
            store.save(self.lease.clone()).await;
        }
    }

    /// Ends the lease: puts do-not-disturb back if it is still what the lease set, and drops the
    /// lease either way.
    async fn end_lease(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        if let Some(restore) = lease.end(&self.store.do_not_disturb()) {
            self.store.set_do_not_disturb(restore, Instant::now());
            self.save_settings().await;
        }
        self.save_lease().await;
    }

    /// Applies the lease's rules to do-not-disturb as it is now: a value other than the one the
    /// lease set (the file was changed while the shell was down, or the lease and the settings
    /// were saved apart by a crash) means someone else changed it, which ends the lease and leaves
    /// do-not-disturb alone; an end that has come puts it back.
    async fn settle_lease(&mut self) {
        let Some(lease) = &self.lease else {
            return;
        };
        if !lease.owns(&self.store.do_not_disturb()) {
            debug!("do-not-disturb was changed by someone else: the lease ends");
            self.lease = None;
            self.save_lease().await;
        } else if lease.expired(SystemTime::now()) {
            self.end_lease().await;
        }
    }

    /// Publishes the state and emits `signals`.
    async fn changed(&mut self, signals: Vec<Outgoing>, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        self.publish(ctx);
        for signal in signals {
            if let Some(served) = &self.served {
                emit(&served.emitter, signal).await?;
            } else {
                debug!("not serving: a signal for an application is dropped");
            }
        }
        Ok(())
    }

    fn publish(&self, ctx: &mut Ctx<Self>) {
        let mut state = self
            .store
            .snapshot(self.served.as_ref().is_some_and(|served| served.owns));
        state.do_not_disturb_lease = self.lease.as_ref().map(Lease::held);
        ctx.publish(state);
    }
}

async fn log_ownership(connection: &Connection, owns: bool) {
    if owns {
        info!("serving notifications");
    } else {
        // notifications go to that server and never reach the shell: the user would see another
        // daemon's banners for the rest of the session, so this isn't an info
        // bounded: it waits on the serving connection, whose reader a full call queue stops
        let owner = tokio::time::timeout(OWNER_LOOKUP, name_owner(connection))
            .await
            .unwrap_or_else(|_elapsed| "unknown (no answer)".to_owned());
        warn!(
            owner,
            "another notification server owns the name; waiting for it to leave"
        );
    }
}

/// The bus's signals about the name: `NameAcquired` and `NameLost`, which it sends this connection
/// alone, and `NameOwnerChanged`, which nothing here reads.
async fn name_signals(connection: &Connection) -> Result<MessageStream, Error> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(BUS)
        .interface(BUS)
        .arg(0, NAME)
        .build()
        .map_err(request_failed)?;
    MessageStream::for_match_rule(rule, connection, None)
        .await
        .map_err(request_failed)
}

/// Who owns `org.freedesktop.Notifications`: its unique name and process id, or what couldn't be
/// found out. Asked on the serving connection, which is safe only while no call can be waiting on
/// the actor: the callers are the moments the name was just lost or not obtained, when none
/// arrives.
async fn name_owner(connection: &Connection) -> String {
    let bus = match DBusProxy::new(connection).await {
        Ok(bus) => bus,
        Err(error) => return format!("unknown ({})", error_chain(&error)),
    };
    let Ok(name) = BusName::try_from(NAME) else {
        return "unknown".to_owned();
    };
    let owner = match bus.get_name_owner(name).await {
        Ok(owner) => owner,
        Err(error) => return format!("unknown ({})", error_chain(&error)),
    };
    match bus
        .get_connection_credentials(BusName::from(owner.clone()))
        .await
    {
        Ok(credentials) => match credentials.process_id() {
            Some(pid) => format!("{owner}, process {pid}"),
            None => owner.to_string(),
        },
        Err(_unreadable) => owner.to_string(),
    }
}

/// Emits `outgoing` to the connection it names alone: the text of an inline reply is for the
/// application it answers, not for every client that listens to the interface.
async fn emit(emitter: &SignalEmitter<'static>, outgoing: Outgoing) -> Result<(), Error> {
    let Outgoing { to, signal } = outgoing;
    let Ok(destination) = BusName::try_from(to) else {
        debug!("a sender whose name doesn't parse; not emitting");
        return Ok(());
    };
    let emitter = &emitter.clone().set_destination(destination);
    let (name, id, result) = match signal {
        Signal::Closed(id, reason) => (
            "NotificationClosed",
            id,
            Server::notification_closed(emitter, id.0, reason.code()).await,
        ),
        Signal::ActivationToken(id, token) => (
            "ActivationToken",
            id,
            Server::activation_token(emitter, id.0, &token).await,
        ),
        Signal::ActionInvoked(id, key) => (
            "ActionInvoked",
            id,
            Server::action_invoked(emitter, id.0, &key).await,
        ),
        Signal::Replied(id, text) => (
            "NotificationReplied",
            id,
            Server::notification_replied(emitter, id.0, &text).await,
        ),
    };
    result.map_err(|source| Error::Emit {
        signal: name,
        source: Box::new(source),
    })?;
    debug!(signal = name, %id, "emitted");
    Ok(())
}

fn request_failed(source: zbus::Error) -> Error {
    Error::RequestName(Box::new(source))
}

#[cfg(test)]
mod tests {
    use atria_core::actor::{Demand, Needs};
    use atria_core::definition::{Demanded, Service as _, Value};
    use atria_test_support::PrivateBus;
    use tempfile::TempDir;
    use tokio::sync::oneshot;

    use super::*;
    use crate::state::{NotificationId, Urgency};

    async fn started(config: &NotificationsConfig) -> (Notifications, Ctx<Notifications>) {
        let mut ctx = Ctx::detached();
        let notifications = Notifications::start(config, &mut ctx).await.unwrap();
        (notifications, ctx)
    }

    fn quiet(dir: &TempDir) -> NotificationsConfig {
        NotificationsConfig::new(
            "unix:path=/nonexistent".to_owned(),
            Some(dir.path().join("atria/notifications.json")),
        )
    }

    fn post(summary: &str) -> Notify {
        Notify {
            summary: summary.into(),
            body: String::new(),
            icon: String::new(),
            urgency: Urgency::Normal,
        }
    }

    #[tokio::test]
    async fn work_is_a_table_of_needs_and_state() {
        let dir = TempDir::new().unwrap();
        let (mut notifications, mut ctx) = started(&quiet(&dir)).await;
        let rows = [
            ("nothing", Needs::default(), vec![]),
            (
                "server",
                Needs::default().place(NotificationServer::default()),
                vec![
                    "server[()](held, ())",
                    "banner-rules[()](held, NotificationServer { low_timeout: 5s, normal_timeout: 10s, max_banners: 10 })",
                ],
            ),
            (
                "hold",
                Needs::default().place(NotificationHold),
                vec!["hold[()](held, ())"],
            ),
            (
                "linger",
                Needs::default().place(NotificationLinger::default()),
                vec!["linger[()](held, NotificationLinger { duration: 0ns })"],
            ),
        ];
        for (placed, needs, expected) in rows {
            assert_eq!(notifications.work(&needs).described(), expected, "{placed}");
        }
        let needs = Needs::default().place(NotificationLinger {
            duration: Duration::from_millis(300),
        });
        assert_eq!(
            notifications.work(&needs).described(),
            ["linger[()](held, NotificationLinger { duration: 300ms })"]
        );

        // a banner's deadline and a lease's end are timers, whatever the windows do
        notifications.notify(post("Soon"), &mut ctx).await.unwrap();
        assert_eq!(
            notifications.work(&Needs::default()).described(),
            ["deadline(at)"]
        );
        // do-not-disturb ends the banner, so its deadline goes
        notifications
            .lease_do_not_disturb(
                LeaseDoNotDisturb {
                    enabled: true,
                    duration: Duration::from_hours(1),
                },
                &mut ctx,
            )
            .await;
        assert_eq!(
            notifications.work(&Needs::default()).described(),
            ["lease(at)"]
        );
    }

    #[tokio::test]
    async fn the_placed_server_limits_the_banners_that_show() {
        let dir = TempDir::new().unwrap();
        let (mut notifications, mut ctx) = started(&quiet(&dir)).await;
        let server = NotificationServer {
            max_banners: 1,
            ..NotificationServer::default()
        };
        notifications.rules(&server, &mut ctx);
        notifications.notify(post("first"), &mut ctx).await.unwrap();
        notifications
            .notify(post("second"), &mut ctx)
            .await
            .unwrap();
        let shown = |ctx: &Ctx<Notifications>| {
            ctx.published()
                .banners
                .iter()
                .filter(|banner| banner.banner)
                .map(|banner| banner.summary.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&ctx), ["first"]);
        // no server placed: the limit goes, and the waiting banner shows
        notifications.unrule(&mut ctx);
        assert_eq!(shown(&ctx), ["second", "first"]);
    }

    #[tokio::test]
    async fn the_server_follows_requests_and_the_name_once_it_is_served() {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let config = NotificationsConfig::new(
            bus.address.clone(),
            Some(dir.path().join("notifications.json")),
        );
        let (mut notifications, mut ctx) = started(&config).await;
        let placed = Needs::default().place(NotificationServer::default());
        assert_eq!(
            notifications.work(&placed).described(),
            [
                "server[()](held, ())",
                "banner-rules[()](held, NotificationServer { low_timeout: 5s, normal_timeout: 10s, max_banners: 10 })"
            ]
        );
        notifications.serve(&mut ctx).await.unwrap();
        assert!(ctx.published().serving);
        assert_eq!(
            notifications.work(&placed).described(),
            [
                "server[()](held, ())",
                "banner-rules[()](held, NotificationServer { low_timeout: 5s, normal_timeout: 10s, max_banners: 10 })",
                "requests",
                "name"
            ]
        );
        notifications.unserve(&mut ctx).await;
        assert!(!ctx.published().serving);
        assert_eq!(
            notifications.work(&placed).described(),
            [
                "server[()](held, ())",
                "banner-rules[()](held, NotificationServer { low_timeout: 5s, normal_timeout: 10s, max_banners: 10 })"
            ]
        );
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_publishes_into_the_ctx() {
        let dir = TempDir::new().unwrap();
        let (mut notifications, mut ctx) = started(&quiet(&dir)).await;
        assert!(!ctx.published().serving);

        notifications
            .notify(post("From the config"), &mut ctx)
            .await
            .unwrap();
        let state = ctx.published();
        assert_eq!(state.notifications.len(), 1);
        assert!(state.notifications[0].own && state.notifications[0].banner);
        let id = state.notifications[0].id;

        // a call of an application, answered with the id it is given
        let (answer, id_sent) = oneshot::channel();
        let mut incoming = Incoming::own("From an app".into(), String::new(), "", Urgency::Low);
        incoming.sender = Some(":1.5".into());
        notifications
            .request(
                Request::Notify {
                    incoming: Box::new(incoming),
                    id: answer,
                },
                &mut ctx,
            )
            .await
            .unwrap();
        assert_eq!(id_sent.await.unwrap(), NotificationId(id.0 + 1));
        assert_eq!(ctx.published().notifications.len(), 2);

        notifications
            .dismiss(
                Dismiss {
                    notification_id: id,
                },
                &mut ctx,
            )
            .await
            .unwrap();
        assert_eq!(ctx.published().notifications.len(), 1);
        notifications
            .dismiss_all(DismissAll, &mut ctx)
            .await
            .unwrap();
        assert_eq!(ctx.published().notifications, []);
    }

    #[tokio::test]
    async fn a_lease_without_a_duration_is_open_and_setting_ends_it() {
        let dir = TempDir::new().unwrap();
        let (mut notifications, mut ctx) = started(&quiet(&dir)).await;
        notifications
            .lease_do_not_disturb(
                LeaseDoNotDisturb {
                    enabled: true,
                    duration: Duration::ZERO,
                },
                &mut ctx,
            )
            .await;
        let state = ctx.published();
        assert!(state.do_not_disturb);
        assert_eq!(state.do_not_disturb_lease.as_ref().unwrap().ends_at, None);
        notifications
            .set_do_not_disturb(SetDoNotDisturb { enabled: true }, &mut ctx)
            .await;
        assert!(ctx.published().do_not_disturb);
        assert!(ctx.published().do_not_disturb_lease.is_none());
    }

    #[test]
    fn what_the_windows_place_reaches_the_demand() {
        let definition = Notifications::definition();
        let mut demanded = Demanded::default();
        for linger in [300.0, 900.0] {
            demanded.call(
                "Notifications",
                "activity-notification-linger",
                vec![Value::Number(linger)],
                1.0,
            );
        }
        demanded.call(
            "Notifications",
            "activity-notification-hold",
            Vec::new(),
            1.0,
        );
        let mut refused = Vec::new();
        let demand = definition.demand(&demanded, &mut |error| refused.push(error.to_string()));
        assert_eq!(refused, Vec::<String>::new());
        assert!(demand.placed::<NotificationHold>().is_some());
        assert_eq!(
            demand.placed::<NotificationLinger>(),
            Some(&NotificationLinger {
                duration: Duration::from_millis(900)
            })
        );
        assert!(demand.placed::<NotificationServer>().is_none());
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default()
        );
    }
}
