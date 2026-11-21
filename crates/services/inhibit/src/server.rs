//! The D-Bus side: `org.freedesktop.ScreenSaver`, as far as inhibiting goes. Calls are read into
//! plain data here and handed to the service's actor, which owns the cookies and answers them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use atria_core::bounded_line;
use tokio::sync::{mpsc, oneshot};
use zbus::fdo;
use zbus::message::Header;

use crate::state::MAX_TEXT;

/// The bus name the server owns.
pub(crate) const NAME: &str = "org.freedesktop.ScreenSaver";
/// Where clients look: the freedesktop name, and the one KDE-era clients (Chromium, mpv) use.
pub(crate) const PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];

/// A call for the actor to answer.
#[derive(Debug)]
pub(crate) enum Request {
    /// `Inhibit` from `sender`; the answer is the cookie, or `None` when the actor holds too many.
    Inhibit {
        sender: String,
        application: String,
        reason: String,
        cookie: oneshot::Sender<Option<u32>>,
    },
    /// `UnInhibit` from `sender`; the answer says whether it held the cookie.
    UnInhibit {
        sender: String,
        cookie: u32,
        known: oneshot::Sender<bool>,
    },
}

/// The interface object; it lives in the connection's object server, at both paths.
#[derive(Debug, Clone)]
pub(crate) struct Server {
    requests: mpsc::Sender<Request>,
    /// Whether logind says the session is locked: written by the actor, read by `GetActive`.
    locked: Arc<AtomicBool>,
}

impl Server {
    pub(crate) fn new(requests: mpsc::Sender<Request>, locked: Arc<AtomicBool>) -> Self {
        Self { requests, locked }
    }

    async fn send(&self, request: Request) -> fdo::Result<()> {
        self.requests
            .send(request)
            .await
            .map_err(|_closed| restarting())
    }
}

/// Calls are handled one at a time, in the order they arrive (`spawn = false`): an `UnInhibit`
/// can't overtake its `Inhibit`. The handlers wait for the actor, which never waits for a reply on
/// this connection: it follows the clients' names over a connection of its own.
#[zbus::interface(name = "org.freedesktop.ScreenSaver", spawn = false)]
impl Server {
    async fn inhibit(
        &self,
        application_name: String,
        reason_for_inhibit: String,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<u32> {
        let sender = sender_of(&header)?;
        let (cookie, answer) = oneshot::channel();
        self.send(Request::Inhibit {
            sender,
            application: bounded_line(application_name, MAX_TEXT),
            reason: bounded_line(reason_for_inhibit, MAX_TEXT),
            cookie,
        })
        .await?;
        answer
            .await
            .map_err(|_dropped| restarting())?
            .ok_or_else(|| fdo::Error::LimitsExceeded("too many inhibitors".into()))
    }

    async fn un_inhibit(&self, cookie: u32, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        let sender = sender_of(&header)?;
        let (known_sender, known) = oneshot::channel();
        self.send(Request::UnInhibit {
            sender,
            cookie,
            known: known_sender,
        })
        .await?;
        if known.await.map_err(|_dropped| restarting())? {
            Ok(())
        } else {
            Err(fdo::Error::InvalidArgs(format!("no inhibitor {cookie}")))
        }
    }

    /// Whether the screensaver is active: whether the session is locked, as logind's
    /// `LockedHint` says.
    fn get_active(&self) -> bool {
        self.locked.load(Ordering::Relaxed)
    }
}

fn sender_of(header: &Header<'_>) -> fdo::Result<String> {
    header
        .sender()
        .map(ToString::to_string)
        .ok_or_else(|| fdo::Error::Failed("the call has no sender".into()))
}

/// The actor that answers calls has ended; the runtime starts a new one with a new connection.
fn restarting() -> fdo::Error {
    fdo::Error::Failed("the idle inhibition service is restarting".into())
}
