//! The D-Bus side: `org.freedesktop.Notifications` on zbus. Calls are read into plain data here
//! and handed to the service's run, which owns the notifications and answers them.

use std::path::PathBuf;

use atria_core::error_chain;
use atria_dbus::{Bus, Sandbox};
use tokio::sync::{OnceCell, mpsc, oneshot};
use tracing::debug;
use zbus::fdo;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;

use crate::hints::{Arguments, Hints, Incoming};
use crate::state::NotificationId;

/// The bus name the server owns.
pub(crate) const NAME: &str = "org.freedesktop.Notifications";
/// The object path the specification puts the server at.
pub(crate) const PATH: &str = "/org/freedesktop/Notifications";
/// What the server does. Not `body-markup`: the body is shown as plain text, so applications
/// send it without markup. Not `action-icons` or `sound`: no icon lookup, no sounds.
const CAPABILITIES: &[&str] = &[
    "actions",
    "body",
    "icon-static",
    "inline-reply",
    "persistence",
];
const SPECIFICATION: &str = "1.2";

/// A call for the actor to answer.
#[derive(Debug)]
pub(crate) enum Request {
    Notify {
        incoming: Box<Incoming>,
        id: oneshot::Sender<NotificationId>,
    },
    /// `CloseNotification` from `sender`; the answer says whether the server kept the notification
    /// and `sender` sent it.
    Close {
        id: NotificationId,
        sender: Option<String>,
        known: oneshot::Sender<bool>,
    },
}

/// The interface object; it lives in the connection's object server.
#[derive(Debug)]
pub(crate) struct Server {
    requests: mpsc::Sender<Request>,
    /// Where `/proc` is, to look at a caller's root.
    proc: PathBuf,
    bus_address: String,
    /// A connection of its own for the credentials lookups, made when a call first needs one.
    /// The serving connection can't make them: once zbus's queue of calls for the object server
    /// is full its reader waits for this handler, and the lookup's reply is read by that reader.
    lookups: OnceCell<Bus>,
}

impl Server {
    pub(crate) fn new(requests: mpsc::Sender<Request>, proc: PathBuf, bus_address: String) -> Self {
        Self {
            requests,
            proc,
            bus_address,
            lookups: OnceCell::new(),
        }
    }

    /// The sandbox `sender` is in; also a sandbox when the lookup connection can't be made.
    async fn sandbox_of(&self, sender: &str) -> Option<Sandbox> {
        let lookups = self
            .lookups
            .get_or_try_init(|| Bus::connect(&self.bus_address))
            .await;
        match lookups {
            Ok(bus) => atria_dbus::sandbox_of(bus.connection(), sender, &self.proc).await,
            Err(error) => {
                debug!(
                    error = error_chain(&error),
                    "no connection for credentials lookups"
                );
                Some(Sandbox::default())
            }
        }
    }

    async fn send(&self, request: Request) -> fdo::Result<()> {
        self.requests
            .send(request)
            .await
            .map_err(|_closed| restarting())
    }
}

/// Calls are handled one at a time, in the order they arrive (`spawn = false`): an application's
/// `CloseNotification` can't overtake its `Notify`.
#[zbus::interface(name = "org.freedesktop.Notifications", spawn = false)]
impl Server {
    #[expect(
        clippy::too_many_arguments,
        reason = "Notify's signature in the specification"
    )]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: Hints,
        expire_timeout: i32,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<u32> {
        let arguments = Arguments {
            app_name,
            replaces_id,
            app_icon,
            summary,
            body,
            actions,
            expire_timeout,
        };
        // converting and shrinking pixels takes long enough to keep off the services thread
        let mut incoming = if hints.has_pixels() {
            atria_core::spawn_blocking(move || hints.incoming(arguments))
                .await
                .map_err(|_failed| restarting())?
        } else {
            hints.incoming(arguments)
        };
        incoming.sender = sender_of(&header);
        if incoming.needs_sandbox_check() {
            let sandbox = match &incoming.sender {
                Some(sender) => self.sandbox_of(sender).await,
                None => Some(Sandbox::default()),
            };
            incoming.restrict_for_sandbox(sandbox);
        }
        let (sender, id) = oneshot::channel();
        self.send(Request::Notify {
            incoming: Box::new(incoming),
            id: sender,
        })
        .await?;
        id.await.map(|id| id.0).map_err(|_dropped| restarting())
    }

    async fn close_notification(
        &self,
        id: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        let (known_sender, known) = oneshot::channel();
        self.send(Request::Close {
            id: NotificationId(id),
            sender: sender_of(&header),
            known: known_sender,
        })
        .await?;
        if known.await.map_err(|_dropped| restarting())? {
            Ok(())
        } else {
            Err(fdo::Error::Failed(format!("no notification {id}")))
        }
    }

    fn get_capabilities(&self) -> Vec<&'static str> {
        CAPABILITIES.to_vec()
    }

    #[zbus(out_args("name", "vendor", "version", "spec_version"))]
    fn get_server_information(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        ("atria", "atria", env!("CARGO_PKG_VERSION"), SPECIFICATION)
    }

    #[zbus(signal)]
    pub(crate) async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(crate) async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(crate) async fn activation_token(
        emitter: &SignalEmitter<'_>,
        id: u32,
        activation_token: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(crate) async fn notification_replied(
        emitter: &SignalEmitter<'_>,
        id: u32,
        text: &str,
    ) -> zbus::Result<()>;
}

/// The unique name of the connection that made the call.
fn sender_of(header: &Header<'_>) -> Option<String> {
    header.sender().map(ToString::to_string)
}

/// The actor that answers calls has stopped serving: the server was unplaced, or the service
/// restarts and serves a new connection.
fn restarting() -> fdo::Error {
    fdo::Error::Failed("the notification server is restarting".into())
}
