//! The watcher side: `org.kde.StatusNotifierWatcher` on zbus. Registrations are read into plain
//! data here and handed to the service's run, which owns the items; the list of registered items
//! is the run's, shared for reading.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::mpsc::{self, error::TrySendError};
use zbus::fdo;
use zbus::message::Header;
use zbus::names::UniqueName;
use zbus::object_server::SignalEmitter;

use crate::item::Address;

/// The bus name the watcher owns.
pub(crate) const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
pub(crate) const WATCHER_INTERFACE: &str = "org.kde.StatusNotifierWatcher";
/// Where the watcher is, by the specification.
pub(crate) const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// The protocol version KDE's watcher reports, the only one there is.
const PROTOCOL_VERSION: i32 = 0;

/// A registration for the run to handle.
#[derive(Debug)]
pub(crate) enum Request {
    Item(Address),
    Host(String),
}

/// The interface object; it lives in the connection's object server.
#[derive(Debug)]
pub(crate) struct Watcher {
    requests: mpsc::Sender<Request>,
    /// The keys of the registered items, in the order they registered.
    registered: Arc<Mutex<Vec<String>>>,
}

impl Watcher {
    pub(crate) fn new(
        requests: mpsc::Sender<Request>,
        registered: Arc<Mutex<Vec<String>>>,
    ) -> Self {
        Self {
            requests,
            registered,
        }
    }

    /// Never waits for room: while this handler waits, zbus's reader can't read the replies the
    /// run is waiting for, and neither makes progress.
    fn send(&self, request: Request) -> fdo::Result<()> {
        self.requests
            .try_send(request)
            .map_err(|error| match error {
                TrySendError::Full(_) => fdo::Error::Failed("the tray is busy; try again".into()),
                TrySendError::Closed(_) => fdo::Error::Failed("the tray is restarting".into()),
            })
    }
}

/// Registrations are handled one at a time, in the order they arrive (`spawn = false`); one that
/// finds the run's queue full is refused.
#[zbus::interface(name = "org.kde.StatusNotifierWatcher", spawn = false)]
impl Watcher {
    /// `service` is a bus name, or an object path on the caller's connection, how libappindicator
    /// registers. Answered before the item is read: it's registered once it has been, or not at
    /// all when its name has no owner.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "zbus calls interface methods with every argument by value"
    )]
    fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
    ) -> fdo::Result<()> {
        let sender = header.sender().map(UniqueName::as_str);
        let address = Address::parse(&service, sender)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("not an item: {service}")))?;
        self.send(Request::Item(address))
    }

    fn register_status_notifier_host(&self, service: String) -> fdo::Result<()> {
        self.send(Request::Host(service))
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.registered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The shell is a host itself.
    #[zbus(property(emits_changed_signal = "const"))]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn protocol_version(&self) -> i32 {
        PROTOCOL_VERSION
    }

    #[zbus(signal)]
    pub(crate) async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(crate) async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub(crate) async fn status_notifier_host_registered(
        emitter: &SignalEmitter<'_>,
    ) -> zbus::Result<()>;
}
