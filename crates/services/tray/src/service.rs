//! The [`Tray`] service: hosts the `StatusNotifierWatcher`, or registers with the one that owns the
//! name, and follows the items and their menus.
//!
//! **What holds the actor up:**
//!
//! - the start of the watcher, which connects to the bus, requests the two names and follows
//!   who owns the watcher's, each call bounded by the 5 s timeout;
//! - a registration, which follows the item's name and subscribes to its owner's signals;
//! - the signals the service emits, which only write to the socket.
//!
//! Everything an item or a menu is asked (properties, pixmaps, calls, layouts) goes out on a call
//! of its own with a 5 s limit, and what is slow to read (pixmaps, icon files) runs on the
//! blocking pool, so an item that hangs or sends a lot holds up nothing else.

use std::collections::BTreeSet;
use std::future::{Future, ready};
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::error_chain;
use atria_dbus::{Bus, Changes, Lenient, METHOD_TIMEOUT, Mirror, Name, Owners, is_sandboxed};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::{debug, info};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::names::{BusName, OwnedUniqueName};
use zbus::object_server::SignalEmitter;
use zbus::{Connection, Message, ObjectPath, OwnedObjectPath};

use crate::Error;
use crate::item::{
    Address, Call, Fetched, Groups, ITEM_INTERFACE, MAX_MIRRORED_BYTES, MAX_PIXMAP_BYTES, MIRRORED,
    Read, TYPED, Tracked, decode, fetch_typed, status,
};
use crate::menu::{self, MENU_INTERFACE, ROOT};
use crate::state::{ItemKey, MenuEntry, MenuEntryId, Pixels, TrayState};
use crate::theme_path;
use crate::view::{
    Activate, ContextMenu, Menu, MenuAboutToShow, MenuClicked, MenuRequested, Scroll,
    SecondaryActivate, TrayView, TrayWatcher,
};
use crate::watcher::{Request, WATCHER_INTERFACE, WATCHER_NAME, WATCHER_PATH, Watcher};

/// Calls from the watcher: a few at a time.
const REQUEST_QUEUE: usize = 32;
/// The most items the tray follows. Applications register a handful each.
const MAX_ITEMS: usize = 128;
/// The most items one connection may have registered.
const MAX_ITEMS_PER_SENDER: usize = 16;
/// How long an item gets to answer; one that doesn't keeps what was read last.
const CALL_TIMEOUT: Duration = METHOD_TIMEOUT;
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Hosts own a name of this form, followed by the process id, for watchers to check.
const HOST_PREFIX: &str = "org.kde.StatusNotifierHost";
/// The size in pixels the service picks items' pixmaps for: crisp for icons of 24 logical pixels
/// at a scale of 2.
const ICON_SIZE: u32 = 48;

/// Where the service finds its bus and what size it picks pixmaps for. Explicit, so that a test
/// can't reach the real bus.
#[derive(Debug, Clone)]
pub struct TrayConfig {
    bus: String,
    icon_size: u32,
    /// Where `/proc` is, which tells a sandboxed item from another.
    proc: PathBuf,
    /// The most bytes of a pixmap property that are read.
    pixmap_cap: usize,
    /// Numbers the hosts the service has been, so each connection's host name is its own.
    hosts: Arc<AtomicU32>,
}

impl TrayConfig {
    /// The config for the bus at `bus`, a D-Bus address (usually
    /// [`atria_dbus::session_bus_address`]). Of the pixmaps an item sends, the state carries the
    /// one closest to `icon_size` pixels: the smallest at least that big, or the largest. Pass the
    /// size icons are drawn at on the output with the largest scale.
    #[must_use]
    pub fn new(bus: String, icon_size: u32) -> Self {
        Self {
            bus,
            icon_size,
            proc: PathBuf::from("/proc"),
            pixmap_cap: MAX_PIXMAP_BYTES,
            hosts: Arc::new(AtomicU32::new(0)),
        }
    }

    /// The machine's own: the session bus, and pixmaps for icons of 24 logical pixels at a scale
    /// of 2.
    #[must_use]
    pub fn system() -> Self {
        Self::new(atria_dbus::session_bus_address(), ICON_SIZE)
    }

    /// Looks for items' roots below `proc` instead of `/proc`: tests make an item look
    /// sandboxed or not.
    #[doc(hidden)]
    #[must_use]
    pub fn with_proc(mut self, proc: PathBuf) -> Self {
        self.proc = proc;
        self
    }

    /// Refuses a pixmap property over `bytes` instead of 8 MiB. For tests: a fake item made with
    /// zbus builds a variant per byte, which takes seconds for 8 MiB on a slow machine, longer
    /// than the 5 s an item has to answer.
    #[doc(hidden)]
    #[must_use]
    pub fn with_pixmap_cap(mut self, bytes: usize) -> Self {
        self.pixmap_cap = bytes;
        self
    }
}

/// Hosts the `StatusNotifierWatcher`, or joins the one that does, while a `Logic` window places
/// [`TrayWatcher`], and follows the items and their menus.
///
/// It connects to the bus and requests `org.kde.StatusNotifierWatcher`, queueing for it and
/// allowing replacement. While it owns the name it is the watcher: applications register their
/// items with it. While another watcher owns it, the service registers with that one as a host and
/// takes its items; it takes over once that watcher leaves. Either way it owns a host name,
/// `org.kde.StatusNotifierHost-<pid>-<n>`.
///
/// Each item is followed by atria-dbus's `Mirror`: read once in full, then re-read in part
/// (`Properties.Get` of the properties a `New…` signal names) when it announces a change. It
/// leaves when its bus name's owner does. An item that doesn't answer within 5 s keeps what was
/// read last.
///
/// Menus are read while a counting window reads the items or calls [`Menu`]: one layout read per
/// item, and one per `LayoutUpdated`.
///
/// Fails with:
///
/// - [`Error::Connect`], [`Error::Bus`], [`Error::RequestName`], [`Error::HostNameTaken`],
///   [`Error::JoinWatcher`], [`Error::Disconnected`], [`Error::Emit`]:
///   [`Recovery::Retry`](atria_core::Recovery), such as a bus that can't be reached or closes the
///   connection, or another watcher that doesn't take the host or list its items. The items are
///   read again after a retry.
pub struct Tray {
    bus: String,
    icon_size: u32,
    proc: PathBuf,
    pixmap_cap: usize,
    hosts: Arc<AtomicU32>,
    requests: mpsc::Receiver<Request>,
    requests_sender: mpsc::Sender<Request>,
    /// The watcher's list of registered items, which the actor keeps.
    registered: Arc<Mutex<Vec<String>>>,
    /// The connection and what follows it, while a [`TrayWatcher`] is placed.
    hosted: Option<Hosted>,
    /// In the order they registered, including those not read yet.
    items: Vec<Tracked>,
    /// The menus that are open or being opened.
    menus: Vec<MenuSession>,
    /// Whether a window reads the items: then every item's menu is kept current, so the first
    /// right click has the entries and the popup its real size.
    following: bool,
    next_menu: u64,
    /// Numbers the hosted connections, so that the end of an old one isn't taken for the end of
    /// the current one and a call's late result finds out its connection is gone.
    serial: u64,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tray")
            .field("items", &self.items.len())
            .field("hosted", &self.hosted.is_some())
            .finish_non_exhaustive()
    }
}

/// A connection that serves the watcher, and what follows it.
struct Hosted {
    connection: Connection,
    emitter: SignalEmitter<'static>,
    /// The items' properties, and the signals of everything the actor follows.
    mirror: Mirror,
    /// The watcher's name, and the names of the items.
    owners: Owners,
    /// The host name this connection owns.
    host: String,
    /// Whether this connection owns the watcher's name, rather than registering with another.
    watching: bool,
    /// The unique name of the other watcher this connection is a host of; its signals come
    /// through the mirror.
    foreign: Option<OwnedUniqueName>,
    serial: u64,
}

/// An open menu.
struct MenuSession {
    /// Tells this menu from an earlier one, whose reads may still finish.
    id: u64,
    item: ItemKey,
    owner: OwnedUniqueName,
    path: OwnedObjectPath,
    /// `None` until the first read is in.
    entries: Option<Vec<MenuEntry>>,
    reading: bool,
    /// The menu announced a change that hasn't been read yet.
    stale: bool,
}

/// The raw replies of a typed read of an item's properties.
#[derive(Debug)]
struct Fetch {
    serial: u64,
    key: ItemKey,
    result: zbus::Result<Vec<(&'static str, Fetched)>>,
}

/// A typed read of an item's properties, deserialized.
#[derive(Debug)]
struct Decoded {
    serial: u64,
    key: ItemKey,
    result: zbus::Result<Vec<Read>>,
}

/// The icon files an item's icons name that are to be loaded.
#[derive(Debug)]
struct FileLoad {
    serial: u64,
    key: ItemKey,
    asked: Vec<String>,
    theme_path: Option<PathBuf>,
}

/// Whether an item is in a sandbox, found out for the files it names.
#[derive(Debug)]
struct Sandboxed {
    load: FileLoad,
    sandboxed: bool,
}

/// The files an item's icons name, loaded or refused.
#[derive(Debug)]
struct Files {
    serial: u64,
    key: ItemKey,
    sandboxed: bool,
    loaded: Vec<(String, Option<Pixels>)>,
}

/// A call on an item that finished.
#[derive(Debug)]
struct Called {
    serial: u64,
    key: ItemKey,
    call: Call,
    result: zbus::Result<()>,
}

/// Registering with another watcher: the items it lists.
#[derive(Debug)]
struct Joined {
    serial: u64,
    result: zbus::Result<Vec<String>>,
}

/// A menu's first read, or a later one.
#[derive(Debug)]
struct MenuRead {
    serial: u64,
    session: u64,
    opened: bool,
    result: zbus::Result<Vec<MenuEntry>>,
}

/// An `AboutToShow` of an entry that finished.
#[derive(Debug)]
struct MenuShown {
    serial: u64,
    session: u64,
    entry: MenuEntryId,
    result: zbus::Result<bool>,
}

impl Service for Tray {
    const NAME: &'static str = "tray";
    const QUEUE: usize = 32;
    type Config = TrayConfig;
    type State = TrayState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<TrayView>()
            .action(Self::activate)
            .action(Self::secondary_activate)
            .action(Self::scroll)
            .action(Self::context_menu)
            .action(Self::menu_about_to_show)
            .action(Self::menu_clicked)
            .function::<Menu, _>()
            .activity::<TrayWatcher>()
            .event::<MenuRequested>();
    }

    fn start(
        config: &TrayConfig,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Error>> {
        let (requests_sender, requests) = mpsc::channel(REQUEST_QUEUE);
        ctx.publish(TrayState::default());
        ready(Ok(Self {
            bus: config.bus.clone(),
            icon_size: config.icon_size,
            proc: config.proc.clone(),
            pixmap_cap: config.pixmap_cap,
            hosts: Arc::clone(&config.hosts),
            requests,
            requests_sender,
            registered: Arc::new(Mutex::new(Vec::new())),
            hosted: None,
            items: Vec::new(),
            menus: Vec::new(),
            following: false,
            next_menu: 0,
            serial: 0,
        }))
    }

    /// Nothing at rest. While a watcher is placed, its connection; once it is hosted, the
    /// registrations, the owners of the names and the mirror, and the menus while the items are read.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        if needs.placed::<TrayWatcher>().is_none() {
            return work;
        }
        work.hold("watcher", Self::watch, Self::unwatch);
        if self.hosted.is_some() {
            work.events("requests", |tray| &mut tray.requests, Self::request)
                .poll("owners", Self::poll_owners, Self::owners_changed)
                .poll("mirror", Self::poll_mirror, Self::mirror_changed);
            if needs.reads(TrayView::ITEMS) {
                work.hold("menus", Self::follow_menus_start, Self::follow_menus_stop);
            }
        }
        work
    }
}

impl Tray {
    /// A primary click: an item that only offers its menu, or refuses `Activate` (libappindicator
    /// implements none), gets `ContextMenu` when it has no dbusmenu, as Plasma does; one that has
    /// a dbusmenu tells the window that clicked to show it.
    fn activate(&mut self, Activate { item_id: id, x, y }: Activate, ctx: &mut Ctx<Self>) {
        let key = ItemKey(id);
        let Some(tracked) = self.find(&key) else {
            return;
        };
        if tracked.item.as_ref().is_some_and(|item| item.item_is_menu) {
            self.context_menu_or_event(&key, x.rounded(), y.rounded(), ctx);
        } else {
            let (x, y) = (x.rounded(), y.rounded());
            self.call(&key, Call::Activate { x, y }, ctx);
        }
    }

    fn secondary_activate(
        &mut self,
        SecondaryActivate { item_id: id, x, y }: SecondaryActivate,
        ctx: &mut Ctx<Self>,
    ) {
        self.call_item(
            &ItemKey(id),
            Call::SecondaryActivate {
                x: x.rounded(),
                y: y.rounded(),
            },
            ctx,
        );
    }

    fn scroll(
        &mut self,
        Scroll {
            item_id: id,
            steps,
            orientation,
        }: Scroll,
        ctx: &mut Ctx<Self>,
    ) {
        let call = Call::Scroll {
            // the item's interface counts down and right as positive
            delta: steps.saturating_neg(),
            orientation: orientation.as_str(),
        };
        self.call_item(&ItemKey(id), call, ctx);
    }

    fn context_menu(
        &mut self,
        ContextMenu { item_id: id, x, y }: ContextMenu,
        ctx: &mut Ctx<Self>,
    ) {
        self.call_item(
            &ItemKey(id),
            Call::ContextMenu {
                x: x.rounded(),
                y: y.rounded(),
            },
            ctx,
        );
    }

    /// Ignored unless the item's menu is open.
    fn menu_about_to_show(
        &mut self,
        MenuAboutToShow {
            item_id: id,
            entry_id,
        }: MenuAboutToShow,
        ctx: &mut Ctx<Self>,
    ) {
        let entry = MenuEntryId(entry_id);
        let Some(menu) = self.open_menu_of(&ItemKey(id)) else {
            return;
        };
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        let (serial, session) = (hosted.serial, menu.id);
        let connection = hosted.connection.clone();
        let (owner, path) = (menu.owner.clone(), menu.path.clone());
        ctx.spawn(
            async move {
                let result = within(menu::about_to_show(
                    &connection,
                    owner.as_str(),
                    path.as_str(),
                    entry,
                ))
                .await;
                MenuShown {
                    serial,
                    session,
                    entry,
                    result,
                }
            },
            Self::menu_shown,
        );
    }

    /// Ignored unless the item's menu is open.
    fn menu_clicked(
        &mut self,
        MenuClicked {
            item_id: id,
            entry_id,
        }: MenuClicked,
        ctx: &mut Ctx<Self>,
    ) {
        let key = ItemKey(id);
        let entry = MenuEntryId(entry_id);
        let Some(menu) = self.open_menu_of(&key) else {
            return;
        };
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        debug!(item = %key, %entry, "clicked");
        let connection = hosted.connection.clone();
        let (owner, path) = (menu.owner.clone(), menu.path.clone());
        ctx.detach(async move {
            if let Err(error) = within(menu::clicked(
                &connection,
                owner.as_str(),
                path.as_str(),
                entry,
            ))
            .await
            {
                debug!(%entry, error = error_chain(&error), "the menu refused the click");
            }
        });
    }
    /// Connects, requests the host's name and the watcher's, and hosts the watcher or registers
    /// with the one that owns the name.
    async fn watch(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        while self.requests.try_recv().is_ok() {}
        let connection = Bus::serving(self.bus.as_str())
            .serve_at(
                WATCHER_PATH,
                Watcher::new(self.requests_sender.clone(), Arc::clone(&self.registered)),
            )
            .build()
            .await
            .map_err(|source| Error::Connect {
                address: self.bus.clone(),
                source: Box::new(source),
            })?;
        let bus = Bus::from_connection(connection.clone());
        let mut mirror = Mirror::new(&bus);
        mirror.cap_bodies(MAX_MIRRORED_BYTES);
        mirror.filter(ITEM_INTERFACE, MIRRORED);
        // before the names are requested, so no change of the watcher's owner in between is missed
        let owners = Owners::follow(&bus, &[Name::Exact(WATCHER_NAME)])
            .await
            .map_err(Error::Bus)?;
        let emitter = SignalEmitter::new(&connection, WATCHER_PATH)
            .map_err(emit_failed("the watcher's signals"))?;
        let number = self.hosts.fetch_add(1, Ordering::Relaxed);
        self.serial += 1;
        let serial = self.serial;
        self.hosted = Some(Hosted {
            connection: connection.clone(),
            emitter,
            mirror,
            owners,
            host: format!("{HOST_PREFIX}-{}-{number}", process::id()),
            watching: false,
            foreign: None,
            serial,
        });
        ctx.spawn(
            async move {
                connection.closed().await;
                serial
            },
            Self::disconnected,
        );
        self.request_names(ctx).await?;
        self.publish(ctx);
        Ok(())
    }

    /// No watcher is placed: the connection closes at once, so a placement later doesn't queue
    /// behind it for the name, and the items go with it.
    async fn unwatch(&mut self, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.take() else {
            return;
        };
        if let Err(error) = hosted.connection.close().await {
            debug!(error = error_chain(&error), "closing the bus connection");
        }
        while self.requests.try_recv().is_ok() {}
        self.items.clear();
        self.menus.clear();
        self.registered_changed();
        self.publish(ctx);
    }

    /// The connection closed: the run ends, unless it was closed on purpose.
    fn disconnected(&mut self, serial: u64, _ctx: &mut Ctx<Self>) -> Result<(), Error> {
        if self.current(serial) {
            return Err(Error::Disconnected);
        }
        Ok(())
    }

    /// Whether `serial` is the hosted connection's.
    fn current(&self, serial: u64) -> bool {
        self.hosted
            .as_ref()
            .is_some_and(|hosted| hosted.serial == serial)
    }

    fn poll_owners(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<BTreeSet<String>, atria_dbus::Error>> {
        match self.hosted.as_mut() {
            Some(hosted) => hosted.owners.poll_changed(cx),
            None => Poll::Pending,
        }
    }

    fn poll_mirror(&mut self, cx: &mut Context<'_>) -> Poll<Result<Changes, atria_dbus::Error>> {
        match self.hosted.as_mut() {
            Some(hosted) => hosted.mirror.poll_changed(cx),
            None => Poll::Pending,
        }
    }

    /// Requests the host's name, then the watcher's, and joins the watcher that owns it, if
    /// another does.
    async fn request_names(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let Some(hosted) = self.hosted.as_ref() else {
            return Ok(());
        };
        let requested = |name: &str| {
            let name = name.to_owned();
            move |source: zbus::Error| match source {
                zbus::Error::NameTaken => Error::HostNameTaken { name },
                source => Error::RequestName {
                    name,
                    source: Box::new(source),
                },
            }
        };
        let connection = hosted.connection.clone();
        connection
            .request_name_with_flags(hosted.host.as_str(), RequestNameFlags::DO_NOT_QUEUE)
            .await
            .map_err(requested(&hosted.host))?;
        let reply = connection
            .request_name_with_flags(WATCHER_NAME, RequestNameFlags::ALLOW_REPLACEMENT)
            .await
            .map_err(requested(WATCHER_NAME))?;
        if matches!(
            reply,
            RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner
        ) {
            self.start_watching().await
        } else {
            self.sync_watcher(ctx).await
        }
    }

    async fn start_watching(&mut self) -> Result<(), Error> {
        let Some(hosted) = self.hosted.as_mut() else {
            return Ok(());
        };
        hosted.watching = true;
        info!("hosting the StatusNotifierWatcher");
        // items that fell back to another way of showing themselves may now register
        Watcher::status_notifier_host_registered(&hosted.emitter)
            .await
            .map_err(emit_failed("StatusNotifierHostRegistered"))
    }

    /// Follows who owns the watcher's name: this connection hosts the watcher once it's the
    /// owner, and registers with another owner as a host.
    async fn sync_watcher(&mut self, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let Some(hosted) = self.hosted.as_mut() else {
            return Ok(());
        };
        let Some(owner) = hosted.owners.owner(WATCHER_NAME).cloned() else {
            return Ok(());
        };
        let ours = hosted
            .connection
            .unique_name()
            .is_some_and(|unique| unique.as_str() == owner.as_str());
        if ours {
            release_foreign(hosted);
            if !hosted.watching {
                self.start_watching().await?;
            }
        } else if hosted.foreign.as_ref() != Some(&owner) {
            if hosted.watching {
                info!("another StatusNotifierWatcher took the name; registering with it as a host");
            } else {
                info!("another StatusNotifierWatcher owns the name; registering with it as a host");
            }
            hosted.watching = false;
            release_foreign(hosted);
            // its signals come through the mirror, which follows all of an owner's
            hosted
                .mirror
                .track(
                    owner.inner(),
                    &ObjectPath::from_static_str_unchecked(WATCHER_PATH),
                    WATCHER_INTERFACE,
                )
                .await
                .map_err(Error::Bus)?;
            hosted.foreign = Some(owner);
            let (connection, host, serial) = (
                hosted.connection.clone(),
                hosted.host.clone(),
                hosted.serial,
            );
            ctx.spawn(
                async move {
                    let result = within(join(&connection, &host)).await;
                    Joined { serial, result }
                },
                Self::joined,
            );
        }
        Ok(())
    }

    /// The other watcher listed its items.
    async fn joined(&mut self, joined: Joined, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let Some(hosted) = self.hosted.as_ref() else {
            return Ok(());
        };
        if hosted.serial != joined.serial || hosted.watching {
            return Ok(());
        }
        let services = joined
            .result
            .map_err(|source| Error::JoinWatcher(Box::new(source)))?;
        debug!(items = services.len(), "registered with the watcher");
        for service in services {
            if let Some(address) = Address::parse(&service, None) {
                self.add(address, ctx).await?;
            } else {
                debug!(service, "the watcher listed what isn't an item");
            }
        }
        Ok(())
    }

    async fn request(&mut self, request: Request, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let Some(hosted) = self.hosted.as_ref() else {
            return Ok(());
        };
        match request {
            Request::Item(address) => self.add(address, ctx).await?,
            Request::Host(service) => {
                debug!(service, "a host registered");
                if hosted.watching {
                    Watcher::status_notifier_host_registered(&hosted.emitter)
                        .await
                        .map_err(emit_failed("StatusNotifierHostRegistered"))?;
                }
            }
        }
        Ok(())
    }

    /// Starts following the item at `address`, unless it's followed already or its name has no
    /// owner. It's shown once the mirror has read its properties.
    async fn add(&mut self, address: Address, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let key = address.key();
        if self.items.iter().any(|tracked| tracked.key == key) {
            debug!(%key, "registered again");
            return Ok(());
        }
        debug!(%key, "registering");
        if self.items.len() >= MAX_ITEMS {
            debug!(%key, "not registered: too many items");
            return Ok(());
        }
        let Some(hosted) = self.hosted.as_mut() else {
            return Ok(());
        };
        let (name, path) = (address.name.clone(), address.path.clone());
        hosted
            .owners
            .follow_name(name.clone())
            .await
            .map_err(Error::Bus)?;
        let Some(owner) = hosted.owners.owner(name.as_str()).cloned() else {
            debug!(%key, "not registered: its name has no owner");
            release_name(&self.items, &mut hosted.owners, &name);
            return Ok(());
        };
        if self
            .items
            .iter()
            .any(|other| other.is_at(owner.as_str(), address.path.as_str()))
        {
            debug!(%key, "registered again under another name");
            release_name(&self.items, &mut hosted.owners, &name);
            return Ok(());
        }
        if self
            .items
            .iter()
            .filter(|other| other.owner == owner)
            .count()
            >= MAX_ITEMS_PER_SENDER
        {
            debug!(%key, "not registered: too many items from its sender");
            release_name(&self.items, &mut hosted.owners, &name);
            return Ok(());
        }
        hosted
            .mirror
            .track(owner.inner(), &path, ITEM_INTERFACE)
            .await
            .map_err(Error::Bus)?;
        self.items.push(Tracked::new(address, owner));
        self.start_typed(&key, TYPED.to_vec(), ctx);
        self.registered_changed();
        if let Some(hosted) = self.hosted.as_ref()
            && hosted.watching
        {
            Watcher::status_notifier_item_registered(&hosted.emitter, &key.0)
                .await
                .map_err(emit_failed("StatusNotifierItemRegistered"))?;
        }
        Ok(())
    }

    /// Stops following the item: its owner left, or the watcher that owns the name says so.
    async fn remove(&mut self, key: &ItemKey, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let Some(index) = self.items.iter().position(|tracked| tracked.key == *key) else {
            return Ok(());
        };
        let tracked = self.items.remove(index);
        debug!(%key, "gone");
        let Some(hosted) = self.hosted.as_mut() else {
            return Ok(());
        };
        hosted
            .mirror
            .untrack(tracked.owner.inner(), &tracked.address.path, ITEM_INTERFACE);
        release_name(&self.items, &mut hosted.owners, &tracked.address.name);
        self.drop_menu(key);
        self.registered_changed();
        if let Some(hosted) = self.hosted.as_ref()
            && hosted.watching
        {
            Watcher::status_notifier_item_unregistered(&hosted.emitter, &key.0)
                .await
                .map_err(emit_failed("StatusNotifierItemUnregistered"))?;
        }
        self.publish(ctx);
        Ok(())
    }

    /// Drops the items whose bus name has another owner, or none, and follows the watcher's name.
    async fn owners_changed(
        &mut self,
        moved: Result<BTreeSet<String>, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let moved = moved.map_err(Error::Bus)?;
        if self.hosted.is_none() {
            return Ok(());
        }
        if moved.contains(WATCHER_NAME) {
            self.sync_watcher(ctx).await?;
        }
        let Some(hosted) = self.hosted.as_ref() else {
            return Ok(());
        };
        let gone: Vec<ItemKey> = self
            .items
            .iter()
            .filter(|tracked| {
                moved.contains(tracked.address.name.as_str())
                    && hosted.owners.owner(tracked.address.name.as_str()) != Some(&tracked.owner)
            })
            .map(|tracked| tracked.key.clone())
            .collect();
        for key in gone {
            self.remove(&key, ctx).await?;
        }
        Ok(())
    }

    /// Takes what the mirror changed: the items that were read or changed are shown anew, the
    /// signals an item sends make some of its properties stale and are read again together, the
    /// open menus' signals say they changed, and the other watcher's say which items it has.
    async fn mirror_changed(
        &mut self,
        changes: Result<Changes, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let changes = changes.map_err(Error::Bus)?;
        for key in &changes.objects {
            if key.interface != ITEM_INTERFACE {
                continue;
            }
            let Some(hosted) = self.hosted.as_ref() else {
                return Ok(());
            };
            if let Some(tracked) = self
                .items
                .iter_mut()
                .find(|tracked| tracked.is_at(key.owner.as_str(), key.path.as_str()))
            {
                tracked.read(&hosted.mirror);
                let key = tracked.key.clone();
                self.load_files(&key, ctx);
            }
        }
        let mut stale: Vec<(ItemKey, Groups)> = Vec::new();
        for message in &changes.signals {
            self.signal(message, ctx, &mut stale).await?;
        }
        for (key, groups) in stale {
            let Some(hosted) = self.hosted.as_mut() else {
                return Ok(());
            };
            if let Some(tracked) = self.items.iter_mut().find(|tracked| tracked.key == key) {
                hosted.mirror.refresh_some(
                    tracked.owner.inner(),
                    &tracked.address.path,
                    ITEM_INTERFACE,
                    &groups.names(),
                );
                tracked.files_stale |= groups.has_icon();
                let typed = groups.typed_names();
                if !typed.is_empty() {
                    self.start_typed(&key, typed, ctx);
                }
            }
        }
        self.follow_menus(ctx);
        self.publish(ctx);
        Ok(())
    }

    async fn signal(
        &mut self,
        message: &Message,
        ctx: &mut Ctx<Self>,
        stale: &mut Vec<(ItemKey, Groups)>,
    ) -> Result<(), Error> {
        let header = message.header();
        let (Some(sender), Some(path), Some(interface), Some(member)) = (
            header.sender(),
            header.path(),
            header.interface(),
            header.member(),
        ) else {
            return Ok(());
        };
        let (sender, path, member) = (sender.as_str(), path.as_str(), member.as_str());
        match interface.as_str() {
            ITEM_INTERFACE => self.item_signal(sender, path, member, message, stale),
            MENU_INTERFACE => self.menu_signal(sender, path, member, ctx),
            WATCHER_INTERFACE if path == WATCHER_PATH => {
                self.watcher_signal(sender, member, message, ctx).await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// A signal an item sends. `NewStatus` carries the status, which is taken from it: the item
    /// may have unexported its object by the time a `Get` arrives.
    fn item_signal(
        &mut self,
        sender: &str,
        path: &str,
        member: &str,
        message: &Message,
        stale: &mut Vec<(ItemKey, Groups)>,
    ) {
        let Some(groups) = Groups::for_signal(member) else {
            return;
        };
        let Some(tracked) = self
            .items
            .iter_mut()
            .find(|tracked| tracked.is_at(sender, path))
        else {
            return;
        };
        debug!(key = %tracked.key, signal = member, "changed");
        if member == "NewStatus"
            && let Ok(named) = message.body().deserialize::<String>()
        {
            tracked.typed.status = Some(status(Some(&named)));
            if let Some(hosted) = self.hosted.as_ref() {
                tracked.read(&hosted.mirror);
            }
            return;
        }
        match stale.iter_mut().find(|(key, _)| *key == tracked.key) {
            Some((_, known)) => *known = known.with(groups),
            None => stale.push((tracked.key.clone(), groups)),
        }
    }

    /// A signal of the watcher that owns the name. While this connection is the watcher, they're
    /// its own and aren't followed.
    async fn watcher_signal(
        &mut self,
        sender: &str,
        member: &str,
        message: &Message,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some(hosted) = self.hosted.as_ref() else {
            return Ok(());
        };
        if hosted.watching
            || hosted
                .foreign
                .as_ref()
                .is_none_or(|foreign| foreign.as_str() != sender)
        {
            return Ok(());
        }
        let Ok(service) = message.body().deserialize::<String>() else {
            return Ok(());
        };
        let Some(address) = Address::parse(&service, None) else {
            debug!(service, "the watcher announced what isn't an item");
            return Ok(());
        };
        match member {
            "StatusNotifierItemRegistered" => self.add(address, ctx).await?,
            "StatusNotifierItemUnregistered" => self.remove(&address.key(), ctx).await?,
            _ => {}
        }
        Ok(())
    }

    /// Reads the properties `names` of the item typed, outside the mirror: at once, or together
    /// with the others asked for meanwhile once the read in flight is done, so a burst of signals
    /// costs two reads at most.
    fn start_typed(&mut self, key: &ItemKey, names: Vec<&'static str>, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        let Some(tracked) = self.items.iter_mut().find(|tracked| tracked.key == *key) else {
            return;
        };
        if tracked.typing {
            for name in names {
                if !tracked.typing_queued.contains(&name) {
                    tracked.typing_queued.push(name);
                }
            }
            return;
        }
        tracked.typing = true;
        let (owner, path) = (tracked.owner.clone(), tracked.address.path.clone());
        let (connection, serial, cap) = (hosted.connection.clone(), hosted.serial, self.pixmap_cap);
        let key = key.clone();
        ctx.spawn(
            async move {
                let result = within(fetch_typed(
                    &connection,
                    owner.as_str(),
                    path.as_str(),
                    &names,
                    cap,
                ))
                .await;
                Fetch {
                    serial,
                    key,
                    result,
                }
            },
            Self::typed_fetched,
        );
    }

    /// The replies are in: they are deserialized on the blocking pool, which counts for the
    /// service.
    fn typed_fetched(&mut self, fetch: Fetch, ctx: &mut Ctx<Self>) {
        if !self.current(fetch.serial) {
            return;
        }
        let Fetch {
            serial,
            key,
            result,
        } = fetch;
        match result {
            Ok(fetched) => {
                let size = self.icon_size;
                ctx.spawn_blocking(
                    move || Decoded {
                        serial,
                        key,
                        result: decode(&fetched, size),
                    },
                    Self::typed_decoded,
                );
            }
            Err(error) => self.typed(&key, Err(error), ctx),
        }
    }

    fn typed_decoded(&mut self, decoded: Decoded, ctx: &mut Ctx<Self>) {
        if self.current(decoded.serial) {
            self.typed(&decoded.key, decoded.result, ctx);
        }
    }

    /// Takes what a typed read found. An item is shown once they were read, found or not.
    fn typed(&mut self, key: &ItemKey, result: zbus::Result<Vec<Read>>, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        let Some(tracked) = self.items.iter_mut().find(|tracked| tracked.key == *key) else {
            return;
        };
        tracked.typing = false;
        let queued = std::mem::take(&mut tracked.typing_queued);
        match result {
            Ok(read) => {
                for read in read {
                    tracked.typed.set(read);
                }
            }
            Err(error) => debug!(
                %key,
                error = error_chain(&error),
                "its pixmaps and tooltip didn't read; keeping what was read last"
            ),
        }
        tracked.typed_read = true;
        tracked.read(&hosted.mirror);
        if !queued.is_empty() {
            self.start_typed(key, queued, ctx);
        }
        self.follow_menus(ctx);
        self.publish(ctx);
        self.load_files(key, ctx);
    }

    /// Loads the files the item's icons name that weren't loaded yet (all of them after a new icon
    /// was announced), unless the item is in a sandbox: a sandboxed sender can name a file it
    /// can't read itself. The check runs once per item.
    fn load_files(&mut self, key: &ItemKey, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        let Some(tracked) = self.items.iter_mut().find(|tracked| tracked.key == *key) else {
            return;
        };
        let names = tracked.file_names();
        let reload = std::mem::take(&mut tracked.files_stale);
        tracked.typed.files.retain(|(name, _)| names.contains(name));
        let asked: Vec<String> = names
            .into_iter()
            .filter(|name| reload || !tracked.typed.files.iter().any(|(file, _)| file == name))
            .collect();
        if asked.is_empty() {
            return;
        }
        for name in &asked {
            if !tracked.typed.files.iter().any(|(file, _)| file == name) {
                tracked.typed.files.push((name.clone(), None));
            }
        }
        let theme_path = tracked
            .item
            .as_ref()
            .and_then(|item| item.icon_theme_path.clone());
        let load = FileLoad {
            serial: hosted.serial,
            key: key.clone(),
            asked,
            theme_path,
        };
        if let Some(sandboxed) = tracked.sandboxed {
            self.load(load, sandboxed, ctx);
            return;
        }
        let (connection, owner, proc) = (
            hosted.connection.clone(),
            tracked.owner.clone(),
            self.proc.clone(),
        );
        ctx.spawn(
            async move {
                let sandboxed = is_sandboxed(&connection, owner.as_str(), &proc).await;
                Sandboxed { load, sandboxed }
            },
            Self::sandbox_checked,
        );
    }

    fn sandbox_checked(&mut self, checked: Sandboxed, ctx: &mut Ctx<Self>) {
        if !self.current(checked.load.serial) {
            return;
        }
        if let Some(tracked) = self
            .items
            .iter_mut()
            .find(|tracked| tracked.key == checked.load.key)
        {
            tracked.sandboxed = Some(checked.sandboxed);
        }
        self.load(checked.load, checked.sandboxed, ctx);
    }

    /// Loads the files on the blocking pool, or takes none of a sandboxed item's.
    fn load(&mut self, load: FileLoad, sandboxed: bool, ctx: &mut Ctx<Self>) {
        let FileLoad {
            serial,
            key,
            asked,
            theme_path,
        } = load;
        if sandboxed {
            let files = Files {
                serial,
                key,
                sandboxed,
                loaded: Vec::new(),
            };
            self.files(files, ctx);
            return;
        }
        let size = self.icon_size;
        ctx.spawn_blocking(
            move || Files {
                serial,
                key,
                sandboxed,
                loaded: asked
                    .into_iter()
                    .map(|name| {
                        let pixels = if atria_pictures::file_path(&name).is_some() {
                            atria_pictures::load(&name, size)
                        } else {
                            theme_path
                                .as_deref()
                                .and_then(|dir| theme_path::find(dir, &name, size))
                        };
                        (name, pixels)
                    })
                    .collect(),
            },
            Self::files,
        );
    }

    /// Takes the pictures loaded from icon files.
    fn files(&mut self, files: Files, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        if hosted.serial != files.serial {
            return;
        }
        let Some(tracked) = self
            .items
            .iter_mut()
            .find(|tracked| tracked.key == files.key)
        else {
            return;
        };
        tracked.sandboxed = Some(files.sandboxed);
        for (name, pixels) in files.loaded {
            if let Some((_, slot)) = tracked
                .typed
                .files
                .iter_mut()
                .find(|(file, _)| *file == name)
                && *slot != pixels
            {
                *slot = pixels;
            }
        }
        tracked.read(&hosted.mirror);
        self.publish(ctx);
    }

    /// The item shown under `key`; logs an action for one that isn't.
    fn find(&self, key: &ItemKey) -> Option<&Tracked> {
        let found = self
            .items
            .iter()
            .find(|tracked| tracked.item.is_some() && tracked.key == *key);
        if found.is_none() {
            debug!(%key, "no such item, dropped an action");
        }
        found
    }

    fn call_item(&mut self, key: &ItemKey, call: Call, ctx: &mut Ctx<Self>) {
        if self.find(key).is_some() {
            self.call(key, call, ctx);
        }
    }

    fn call(&mut self, key: &ItemKey, call: Call, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        let Some(tracked) = self.items.iter().find(|tracked| tracked.key == *key) else {
            return;
        };
        debug!(%key, method = call.method(), "calling");
        let (owner, path) = (tracked.owner.clone(), tracked.address.path.clone());
        let (connection, serial, key) = (hosted.connection.clone(), hosted.serial, key.clone());
        ctx.spawn(
            async move {
                let result = within(call.send(&connection, owner.as_str(), path.as_str())).await;
                Called {
                    serial,
                    key,
                    call,
                    result,
                }
            },
            Self::called,
        );
    }

    fn called(&mut self, called: Called, ctx: &mut Ctx<Self>) {
        let Called {
            serial,
            key,
            call,
            result,
        } = called;
        let Err(error) = result else {
            return;
        };
        debug!(%key, method = call.method(), error = error_chain(&error), "the item refused a call");
        if self.current(serial)
            && let Call::Activate { x, y } = call
        {
            self.context_menu_or_event(&key, x, y, ctx);
        }
    }

    /// Asks the item for a context menu of its own when it has no dbusmenu; with one, tells the
    /// window that clicked to show it (`Tray.menu`).
    fn context_menu_or_event(&mut self, key: &ItemKey, x: i32, y: i32, ctx: &mut Ctx<Self>) {
        let has_menu = self.items.iter().any(|tracked| {
            tracked.key == *key && tracked.item.as_ref().is_some_and(|item| item.has_menu)
        });
        if has_menu {
            ctx.emit(MenuRequested {
                item_id: key.0.clone(),
            });
        } else {
            self.call(key, Call::ContextMenu { x, y }, ctx);
        }
    }

    /// A window reads the items: every menu is followed.
    fn follow_menus_start(&mut self, ctx: &mut Ctx<Self>) {
        self.following = true;
        self.follow_menus(ctx);
    }

    /// No window reads the items: the menus close, and their signals are ignored from then on.
    fn follow_menus_stop(&mut self, ctx: &mut Ctx<Self>) {
        self.following = false;
        if !self.menus.is_empty() {
            self.menus.clear();
            self.publish(ctx);
        }
    }

    /// Ends the menu session of `key`; the item's entries leave the state with the next publish.
    fn drop_menu(&mut self, key: &ItemKey) {
        self.menus.retain(|menu| menu.item != *key);
    }

    /// Opens the menus of the items that are published, have a dbusmenu and aren't open.
    fn follow_menus(&mut self, ctx: &mut Ctx<Self>) {
        if !self.following {
            return;
        }
        let keys: Vec<ItemKey> = self
            .items
            .iter()
            .filter(|tracked| tracked.item.as_ref().is_some_and(|item| item.has_menu))
            .map(|tracked| tracked.key.clone())
            .collect();
        for key in keys {
            if !self.menus.iter().any(|menu| menu.item == key) {
                self.start_menu(&key, ctx);
            }
        }
    }

    fn start_menu(&mut self, key: &ItemKey, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        let Some(tracked) = self.items.iter().find(|tracked| tracked.key == *key) else {
            return;
        };
        let Some(path) = tracked.menu.clone() else {
            debug!(%key, "the item has no menu");
            return;
        };
        let owner = tracked.owner.clone();
        debug!(item = %key, "opening the menu");
        let id = self.next_menu;
        self.next_menu = self.next_menu.wrapping_add(1);
        let (connection, serial) = (hosted.connection.clone(), hosted.serial);
        let (task_owner, task_path) = (owner.clone(), path.clone());
        ctx.spawn(
            async move {
                let result =
                    read_opened(&connection, task_owner.as_str(), task_path.as_str()).await;
                MenuRead {
                    serial,
                    session: id,
                    opened: true,
                    result,
                }
            },
            Self::menu_read,
        );
        self.menus.push(MenuSession {
            id,
            item: key.clone(),
            owner,
            path,
            entries: None,
            reading: true,
            stale: false,
        });
    }

    /// The open menu `session`, if it still is.
    fn session(&mut self, session: u64) -> Option<&mut MenuSession> {
        self.menus.iter_mut().find(|menu| menu.id == session)
    }

    /// The menus' own signals come with the item owners', through the mirror.
    fn menu_signal(&mut self, sender: &str, path: &str, member: &str, ctx: &mut Ctx<Self>) {
        if !matches!(member, "LayoutUpdated" | "ItemsPropertiesUpdated") {
            return;
        }
        let mut changed = Vec::new();
        for menu in &mut self.menus {
            if menu.owner.as_str() == sender && menu.path.as_str() == path {
                debug!(item = %menu.item, "the menu changed");
                menu.stale = true;
                changed.push(menu.id);
            }
        }
        for session in changed {
            self.start_menu_read(session, ctx);
        }
    }

    /// Reads the menu `session` again if it announced a change and isn't being read.
    fn start_menu_read(&mut self, session: u64, ctx: &mut Ctx<Self>) {
        let Some(hosted) = self.hosted.as_ref() else {
            return;
        };
        let (connection, serial) = (hosted.connection.clone(), hosted.serial);
        let Some(menu) = self.session(session) else {
            return;
        };
        if menu.reading || !menu.stale {
            return;
        }
        menu.reading = true;
        menu.stale = false;
        let (owner, path) = (menu.owner.clone(), menu.path.clone());
        ctx.spawn(
            async move {
                let result = within(menu::read_layout(
                    &connection,
                    owner.as_str(),
                    path.as_str(),
                ))
                .await;
                MenuRead {
                    serial,
                    session,
                    opened: false,
                    result,
                }
            },
            Self::menu_read,
        );
    }

    /// A read of a menu is in. A menu whose first read failed closes, and is asked for again at
    /// the next change of the items; a failed later read keeps what was read last.
    fn menu_read(&mut self, read: MenuRead, ctx: &mut Ctx<Self>) {
        if !self.current(read.serial) {
            return;
        }
        let MenuRead {
            session,
            opened,
            result,
            ..
        } = read;
        let Some(menu) = self.session(session) else {
            return;
        };
        menu.reading = false;
        match result {
            Ok(entries) => {
                menu.entries = Some(entries);
                self.publish(ctx);
            }
            Err(error) if opened => {
                debug!(item = %menu.item, error = error_chain(&error), "the menu didn't read; closing it");
                self.menus.retain(|menu| menu.id != session);
                return;
            }
            Err(error) => debug!(
                item = %menu.item,
                error = error_chain(&error),
                "reading the menu again failed; keeping what was read last"
            ),
        }
        self.start_menu_read(session, ctx);
    }

    fn menu_shown(&mut self, shown: MenuShown, ctx: &mut Ctx<Self>) {
        if !self.current(shown.serial) {
            return;
        }
        match shown.result {
            Ok(true) => {
                if let Some(menu) = self.session(shown.session) {
                    menu.stale = true;
                    self.start_menu_read(shown.session, ctx);
                }
            }
            Ok(false) => {}
            Err(error) => {
                debug!(entry = %shown.entry, error = error_chain(&error), "AboutToShow failed");
            }
        }
    }

    /// The open menu of `key`, if it has been read; logs an action for any other.
    fn open_menu_of(&self, key: &ItemKey) -> Option<&MenuSession> {
        let menu = self
            .menus
            .iter()
            .find(|menu| menu.item == *key && menu.entries.is_some());
        if menu.is_none() {
            debug!(%key, "the item's menu isn't open, dropped an action");
        }
        menu
    }

    fn registered_changed(&self) {
        let keys = self
            .items
            .iter()
            .map(|tracked| tracked.key.0.clone())
            .collect();
        *self
            .registered
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = keys;
    }

    /// Publishes the items whose properties have been read, in registration order.
    fn publish(&self, ctx: &mut Ctx<Self>) {
        ctx.publish(TrayState {
            items: self
                .items
                .iter()
                .filter_map(|tracked| tracked.item.clone())
                .collect(),
            menus: self
                .menus
                .iter()
                .filter_map(|menu| Some((menu.item.clone(), menu.entries.clone()?)))
                .collect(),
        });
    }
}

/// Stops following the other watcher's signals.
fn release_foreign(hosted: &mut Hosted) {
    if let Some(old) = hosted.foreign.take() {
        hosted.mirror.untrack(
            old.inner(),
            &ObjectPath::from_static_str_unchecked(WATCHER_PATH),
            WATCHER_INTERFACE,
        );
    }
}

/// Stops following the bus name, unless another item's address has it.
fn release_name(items: &[Tracked], owners: &mut Owners, name: &BusName<'_>) {
    if items
        .iter()
        .all(|tracked| tracked.address.name.as_str() != name.as_str())
    {
        owners.unfollow_name(name);
    }
}

/// Opens a menu: lets the application fill it in (`AboutToShow` on the root, which not every
/// application implements), and reads it.
async fn read_opened(
    connection: &Connection,
    owner: &str,
    path: &str,
) -> zbus::Result<Vec<MenuEntry>> {
    if let Err(error) = within(menu::about_to_show(connection, owner, path, ROOT)).await {
        debug!(
            error = error_chain(&error),
            "AboutToShow on the menu failed"
        );
    }
    within(menu::read_layout(connection, owner, path)).await
}

/// Registers `host` with the watcher that owns the name and reads the items it lists.
async fn join(connection: &Connection, host: &str) -> zbus::Result<Vec<String>> {
    connection
        .call_method(
            Some(WATCHER_NAME),
            WATCHER_PATH,
            Some(WATCHER_INTERFACE),
            "RegisterStatusNotifierHost",
            &(host,),
        )
        .await?;
    let reply = connection
        .call_method(
            Some(WATCHER_NAME),
            WATCHER_PATH,
            Some(PROPERTIES),
            "Get",
            &(WATCHER_INTERFACE, "RegisteredStatusNotifierItems"),
        )
        .await?;
    Ok(reply
        .body()
        .deserialize::<Lenient<Vec<String>>>()?
        .0
        .unwrap_or_default())
}

/// `call`, or an error once [`CALL_TIMEOUT`] has passed without an answer.
async fn within<T>(call: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    timeout(CALL_TIMEOUT, call)
        .await
        .unwrap_or_else(|_elapsed| {
            Err(zbus::Error::Failure(format!(
                "no answer within {CALL_TIMEOUT:?}"
            )))
        })
}

fn emit_failed(signal: &'static str) -> impl FnOnce(zbus::Error) -> Error {
    move |source| Error::Emit {
        signal,
        source: Box::new(source),
    }
}

#[cfg(test)]
mod tests {
    use crate::view::{TrayImages, TrayMenuRow};
    use atria_core::actor::Demand;
    use atria_core::definition::{Demanded, FunctionOver as _, Length, Service as _, Value};
    use atria_dbus::Props;
    use atria_test_support::PrivateBus;
    use zbus::names::UniqueName;

    use super::*;
    use crate::item::{Typed, item_of};
    use crate::state::{Item, MenuEntryKind, Toggle};

    fn quiet() -> TrayConfig {
        TrayConfig::new("unix:path=/nonexistent".to_owned(), 32)
    }

    async fn started(config: &TrayConfig) -> (Tray, Ctx<Tray>) {
        let mut ctx = Ctx::detached();
        let tray = Tray::start(config, &mut ctx).await.unwrap();
        (tray, ctx)
    }

    fn tracked(name: &str, shown: bool) -> Tracked {
        let address = Address::parse(&format!(":1.5/{name}"), None).unwrap();
        let mut tracked = Tracked::new(address, OwnedUniqueName::try_from(":1.5").unwrap());
        if shown {
            let (item, _menu) = item_of(
                tracked.key.clone(),
                &Props::from_entries([]),
                &Typed::default(),
            );
            tracked.item = Some(Item {
                title: name.to_owned(),
                ..item
            });
        }
        tracked
    }

    fn entry() -> MenuEntry {
        MenuEntry {
            id: MenuEntryId(1),
            parent: MenuEntryId(0),
            depth: 0,
            kind: MenuEntryKind::Standard,
            label: "Open".into(),
            enabled: true,
            toggle: Toggle::None,
            icon: None,
            has_submenu: false,
        }
    }

    #[tokio::test]
    async fn the_state_has_the_items_that_were_read_in_registration_order() {
        let (mut tray, mut ctx) = started(&quiet()).await;
        tray.items = vec![tracked("A", true), tracked("B", false), tracked("C", true)];
        tray.publish(&mut ctx);
        let titles: Vec<_> = ctx
            .published()
            .items
            .iter()
            .map(|item| item.title.as_str())
            .collect();
        assert_eq!(titles, ["A", "C"]);
        tray.items.clear();
        tray.publish(&mut ctx);
        assert_eq!(*ctx.published(), TrayState::default());
    }

    #[tokio::test]
    async fn work_is_a_table_of_needs_and_state() {
        let bus = PrivateBus::start();
        let (mut tray, mut ctx) = started(&TrayConfig::new(bus.address.clone(), 32)).await;
        let reading = || Needs::<Tray>::default().read(TrayView::ITEMS);
        let placed = || Needs::<Tray>::default().place(TrayWatcher);
        let placed_reading = || placed().read(TrayView::ITEMS);

        // nothing is placed, nothing is followed, whatever is read
        for needs in [Needs::default(), reading()] {
            assert_eq!(
                tray.work(&needs).described(),
                Vec::<String>::new(),
                "{needs:?}"
            );
        }
        // placed, not connected yet: the watcher's start
        assert_eq!(tray.work(&placed()).described(), ["watcher[()](held, ())"]);

        tray.watch(&mut ctx).await.unwrap();
        assert_eq!(
            tray.work(&placed()).described(),
            ["watcher[()](held, ())", "requests", "owners", "mirror"]
        );
        // the items are read: every menu is followed
        assert_eq!(
            tray.work(&placed_reading()).described(),
            [
                "watcher[()](held, ())",
                "requests",
                "owners",
                "mirror",
                "menus[()](held, ())",
            ]
        );
        // unplaced again, the connection goes and the work with it
        assert_eq!(tray.work(&reading()).described(), Vec::<String>::new());
        tray.unwatch(&mut ctx).await;
        assert_eq!(tray.work(&placed()).described(), ["watcher[()](held, ())"]);
    }

    #[test]
    fn what_the_windows_place_and_read_reaches_the_demand() {
        let definition = Tray::definition();
        let mut demanded = Demanded::default();
        demanded.call("Tray", "activity-tray-watcher", Vec::new(), 1.0);
        demanded.call("Tray", "menu", vec![Value::from("a")], 1.0);
        let mut refused = Vec::new();
        let demand = definition.demand(&demanded, &mut |error| refused.push(error.to_string()));
        assert_eq!(refused, Vec::<String>::new());
        assert!(demand.placed::<TrayWatcher>().is_some());
        // calling the menu reads the items
        assert!(demand.reads(TrayView::ITEMS));
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default()
        );
    }

    #[tokio::test]
    async fn activating_an_item_that_only_offers_its_menu_tells_the_window_to_show_it() {
        let (mut tray, mut ctx) = started(&quiet()).await;
        let mut menu_only = tracked("A", true);
        if let Some(item) = menu_only.item.as_mut() {
            item.item_is_menu = true;
            item.has_menu = true;
        }
        let key = menu_only.key.clone();
        tray.items = vec![menu_only];
        tray.activate(
            Activate {
                item_id: key.0.clone(),
                x: Length(0.0),
                y: Length(0.0),
            },
            &mut ctx,
        );
        Ctx::settle(&mut tray, &mut ctx).await.unwrap();
        let events: Vec<_> = ctx.emitted::<MenuRequested>().collect();
        assert_eq!(events, [&MenuRequested { item_id: key.0 }]);
        // an item that isn't there is dropped
        tray.activate(
            Activate {
                item_id: "org.example.Gone/StatusNotifierItem".into(),
                x: Length(0.0),
                y: Length(0.0),
            },
            &mut ctx,
        );
        assert_eq!(ctx.emitted::<MenuRequested>().count(), 1);
    }

    #[tokio::test]
    async fn a_menu_that_was_read_is_in_the_state_and_a_menu_that_goes_is_empty_again() {
        let (mut tray, mut ctx) = started(&quiet()).await;
        let mut item = tracked("A", true);
        if let Some(offered) = item.item.as_mut() {
            offered.has_menu = true;
        }
        let key = item.key.clone();
        tray.items = vec![item];
        tray.menus.push(MenuSession {
            id: 7,
            item: key.clone(),
            owner: OwnedUniqueName::try_from(":1.5").unwrap(),
            path: OwnedObjectPath::try_from("/MenuBar").unwrap(),
            entries: Some(vec![entry()]),
            reading: false,
            stale: false,
        });
        tray.publish(&mut ctx);
        let ask = Menu {
            item_id: key.0.clone(),
        };
        let answer = |ctx: &Ctx<Tray>| ask.answer_over(ctx.published(), &TrayImages::default());
        assert_eq!(answer(&ctx).entries.len(), 1);
        tray.drop_menu(&key);
        tray.publish(&mut ctx);
        assert!(tray.menus.is_empty());
        assert_eq!(answer(&ctx), TrayMenuRow::default());
    }

    /// An item whose pixmap is 16 KiB.
    struct Bulky;

    type ToolTip = (String, Vec<(i32, i32, Vec<u8>)>, String, String);

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl Bulky {
        #[zbus(property(emits_changed_signal = "false"))]
        fn title(&self) -> String {
            "Bulky".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn tool_tip(&self) -> ToolTip {
            (
                String::new(),
                vec![(64, 64, vec![0; 64 * 64 * 4])],
                "Tip".into(),
                "Text".into(),
            )
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
            vec![(64, 64, vec![0; 64 * 64 * 4])]
        }
    }

    #[tokio::test]
    async fn an_items_pixmaps_and_tooltip_are_not_in_the_mirror() {
        let daemon = PrivateBus::start();
        let app = zbus::connection::Builder::address(daemon.address.as_str())
            .serve_at("/StatusNotifierItem", Bulky)
            .build()
            .await
            .unwrap();
        let bus = Bus::connect(&daemon.address).await.unwrap();
        let mut mirror = Mirror::new(&bus);
        mirror.filter(ITEM_INTERFACE, MIRRORED);
        let owner = UniqueName::try_from(app.unique_name().unwrap().as_str()).unwrap();
        let path = ObjectPath::try_from("/StatusNotifierItem").unwrap();
        mirror.track(&owner, &path, ITEM_INTERFACE).await.unwrap();
        mirror.settle().await.unwrap();

        let props = mirror.get(&owner, &path, ITEM_INTERFACE).unwrap();
        assert_eq!(props.get::<String>("Title").as_deref(), Some("Bulky"));
        assert!(
            props
                .get::<Vec<(i32, i32, Vec<u8>)>>("IconPixmap")
                .is_none()
        );
        assert!(props.get::<ToolTip>("ToolTip").is_none());
        // the typed read finds them
        let fetched = fetch_typed(
            bus.connection(),
            owner.as_str(),
            path.as_str(),
            &TYPED,
            MAX_PIXMAP_BYTES,
        )
        .await
        .unwrap();
        let read = decode(&fetched, 32).unwrap();
        let icon = read
            .iter()
            .find_map(|read| match read {
                Read::Pixmap("IconPixmap", pixels) => pixels.as_ref(),
                _ => None,
            })
            .unwrap();
        assert_eq!(icon.width(), 64);
        let tooltip = read.iter().find_map(|read| match read {
            Read::Tooltip(tooltip) => Some(tooltip),
            Read::Pixmap(..) => None,
        });
        assert_eq!(tooltip.map(|tooltip| tooltip.text.as_str()), Some("Text"));
        // a reply over the cap isn't deserialized
        let refused = fetch_typed(bus.connection(), owner.as_str(), path.as_str(), &TYPED, 100)
            .await
            .unwrap();
        assert!(
            refused
                .iter()
                .all(|(_, fetched)| matches!(fetched, Fetched::Oversized | Fetched::Absent)),
            "{refused:?}"
        );
        assert!(decode(&refused, 32).unwrap().iter().all(|read| match read {
            Read::Pixmap(_, pixels) => pixels.is_none(),
            Read::Tooltip(tooltip) => tooltip.text.is_empty(),
        }));
    }
}
