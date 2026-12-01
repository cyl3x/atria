//! The tray service on the actor runtime, against a private `dbus-daemon` with fake applications:
//! items registered by name and by path, items leaving, changes they announce, another watcher
//! that owns the name, menus read on demand, the watcher served only while it is placed, and the
//! bus going away. A monitor connection counts the property reads an item is asked for.
//!
//! Real time: the bus is another process, and a paused clock would race it. Each test runs on a
//! `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atria_core::Availability;
use atria_core::actor::{Demand, DemandOf};
use atria_core::definition::{FunctionOver as _, Length};
use atria_test_support::{PrivateBus, until};
use atria_tray::{
    Activate, Category, ContextMenu, Item, ItemKey, Menu, MenuAboutToShow, MenuClicked,
    MenuRequested, Scroll, SecondaryActivate, Status, ToggleKind, Tray, TrayConfig, TrayImages,
    TrayMenuRow, TrayState, TrayView, TrayWatcher,
};
use atria_tray::{MenuEntryKind, Orientation, ToggleState};
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::timeout;
use zbus::Connection;
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
/// The pixmap size the service is created with.
const ICON_SIZE: u32 = 32;
/// A wait that should end fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long something that shouldn't happen is waited for.
const QUIET: Duration = Duration::from_millis(300);

type Running = atria_test_support::Running<Tray>;

/// The process's metrics add up every running tray service, so the test that counts them takes
/// this alone while the others share it.
static METRICS: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    let _shared = METRICS.read().await;
    LocalSet::new().run_until(test).await;
}

/// [`local`], with no other test's tray service running.
async fn alone(test: impl Future<Output = ()>) {
    let _alone = METRICS.write().await;
    LocalSet::new().run_until(test).await;
}

async fn connect(bus: &PrivateBus) -> Connection {
    zbus::connection::Builder::address(bus.address.as_str())
        .build()
        .await
        .unwrap()
}

/// What a `Logic` window that hosts the tray places.
fn watching() -> DemandOf<Tray> {
    Demand::default().place(TrayWatcher)
}

/// [`watching`], with a window that reads the items, so every menu is followed.
fn reading() -> DemandOf<Tray> {
    Demand::default().place(TrayWatcher).read(TrayView::ITEMS)
}

/// What a window's `Tray.menu(id)` shows of `state`.
fn menu_in(state: &TrayState, key: &ItemKey) -> TrayMenuRow {
    menu_of(key).answer_over(state, &TrayImages::default())
}

fn menu_of(key: &ItemKey) -> Menu {
    Menu {
        item_id: key.0.clone(),
    }
}

fn started(config: TrayConfig) -> Running {
    let running = Running::start(config);
    running.mailbox.demand(watching());
    running
}

fn start(bus: &PrivateBus) -> Running {
    started(TrayConfig::new(bus.address.clone(), ICON_SIZE))
}

/// Waits until the service is available and owns the watcher's name.
async fn hosted(running: &mut Running, bus: &PrivateBus) {
    running.reach(&Availability::Available).await;
    let client = connect(bus).await;
    timeout(PATIENCE, async {
        while owner(&client, WATCHER).await.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the service never took the watcher's name");
}

/// Waits until the item is shown and returns it.
async fn item(running: &mut Running, key: &ItemKey) -> Item {
    let state = until(&mut running.snapshot, |state| {
        state.items.iter().any(|item| item.key == *key)
    })
    .await;
    state
        .items
        .iter()
        .find(|item| item.key == *key)
        .unwrap()
        .clone()
}

fn state_of(running: &Running) -> TrayState {
    (*running.snapshot.borrow().value).clone()
}

/// What a fake application records: the methods called on it, in order.
#[derive(Clone)]
struct Calls(mpsc::UnboundedSender<String>);

impl Calls {
    fn record(&self, call: String) {
        // the test may have stopped listening
        self.0.send(call).unwrap_or_default();
    }
}

struct CallLog(mpsc::UnboundedReceiver<String>);

impl CallLog {
    async fn next(&mut self) -> String {
        timeout(PATIENCE, self.0.recv())
            .await
            .expect("no call came")
            .unwrap()
    }

    /// The calls that come until none has for a while.
    async fn until_quiet(&mut self) -> Vec<String> {
        let mut calls = Vec::new();
        while let Ok(Some(call)) = timeout(QUIET, self.0.recv()).await {
            calls.push(call);
        }
        calls
    }
}

fn calls() -> (Calls, CallLog) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (Calls(sender), CallLog(receiver))
}

type Pixmap = (i32, i32, Vec<u8>);

/// An item's properties, which the test changes.
#[derive(Debug, Clone)]
struct Properties {
    title: String,
    status: String,
    icon_name: String,
    icon_theme_path: String,
    icon_pixmap: Vec<Pixmap>,
    tooltip: (String, Vec<Pixmap>, String, String),
    item_is_menu: bool,
    menu: OwnedObjectPath,
    /// `Activate` answers an error, as the items that implement none do.
    activate_refused: bool,
}

impl Default for Properties {
    fn default() -> Self {
        Self {
            title: "Fake".into(),
            status: "Active".into(),
            icon_name: "fake-icon".into(),
            icon_theme_path: String::new(),
            icon_pixmap: Vec::new(),
            tooltip: (
                String::new(),
                Vec::new(),
                "Fake".into(),
                "A fake item".into(),
            ),
            item_is_menu: false,
            menu: path("/NO_DBUSMENU"),
            activate_refused: false,
        }
    }
}

fn path(path: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(path).unwrap()
}

/// A square pixmap of one colour, in network byte order.
fn pixmap(side: i32, argb: [u8; 4]) -> Pixmap {
    (
        side,
        side,
        argb.repeat(usize::try_from(side * side).unwrap()),
    )
}

const AYATANA_PATH: &str = "/org/ayatana/NotificationItem/fake";

type Layout = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

/// A menu whose root has its children as structs.
type StructLayout = (
    i32,
    HashMap<String, OwnedVariant>,
    Vec<(i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>)>,
);

fn entry(id: i32, properties: &[(&str, Variant<'static>)], children: Vec<Layout>) -> Layout {
    (
        id,
        properties
            .iter()
            .map(|(name, value)| {
                (
                    (*name).to_owned(),
                    OwnedVariant::try_from(value.clone()).unwrap(),
                )
            })
            .collect(),
        children
            .into_iter()
            .map(|child| OwnedVariant::try_from(Variant::from(child)).unwrap())
            .collect(),
    )
}

fn menu_layout(open_label: &str) -> Layout {
    entry(
        0,
        &[("children-display", Variant::from("submenu"))],
        vec![
            entry(
                1,
                &[("label", Variant::from(open_label.to_owned()))],
                vec![],
            ),
            entry(2, &[("type", Variant::from("separator"))], vec![]),
            entry(
                3,
                &[
                    ("label", Variant::from("_More")),
                    ("children-display", Variant::from("submenu")),
                ],
                vec![entry(
                    4,
                    &[
                        ("label", Variant::from("Mute")),
                        ("toggle-type", Variant::from("checkmark")),
                        ("toggle-state", Variant::from(1_i32)),
                    ],
                    vec![],
                )],
            ),
            entry(5, &[("visible", Variant::from(false))], vec![]),
        ],
    )
}

/// The applications' and the other watcher's D-Bus objects.
#[expect(
    clippy::used_underscore_binding,
    clippy::needless_pass_by_value,
    reason = "zbus calls interface methods on the object, with every argument by value"
)]
mod fakes {
    use std::sync::{Arc, Mutex};

    use zbus::{OwnedObjectPath, OwnedVariant};

    use super::{AYATANA_PATH, Calls, Layout, Pixmap, Properties, StructLayout, path};

    /// An item as `KStatusNotifierItem` and Qt export it: every property, every method.
    pub(super) struct KdeItem {
        pub(super) properties: Arc<Mutex<Properties>>,
        pub(super) calls: Calls,
    }

    impl KdeItem {
        fn get(&self) -> Properties {
            self.properties.lock().unwrap().clone()
        }
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl KdeItem {
        #[zbus(property(emits_changed_signal = "false"))]
        fn id(&self) -> String {
            "fake".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn category(&self) -> String {
            "Communications".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn title(&self) -> String {
            self.calls.record("Get Title".into());
            self.get().title
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn status(&self) -> String {
            self.get().status
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn icon_name(&self) -> String {
            self.get().icon_name
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn icon_theme_path(&self) -> String {
            self.get().icon_theme_path
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn icon_pixmap(&self) -> Vec<Pixmap> {
            self.get().icon_pixmap
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn attention_icon_name(&self) -> String {
            String::new()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
            self.get().tooltip
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn item_is_menu(&self) -> bool {
            self.get().item_is_menu
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn menu(&self) -> OwnedObjectPath {
            self.get().menu
        }

        fn activate(&self, x: i32, y: i32) -> zbus::fdo::Result<()> {
            self.calls.record(format!("Activate {x} {y}"));
            if self.get().activate_refused {
                return Err(zbus::fdo::Error::NotSupported("no Activate".into()));
            }
            Ok(())
        }

        fn secondary_activate(&self, x: i32, y: i32) {
            self.calls.record(format!("SecondaryActivate {x} {y}"));
        }

        fn context_menu(&self, x: i32, y: i32) {
            self.calls.record(format!("ContextMenu {x} {y}"));
        }

        fn scroll(&self, delta: i32, orientation: String) {
            self.calls.record(format!("Scroll {delta} {orientation}"));
        }
    }

    /// An item as libayatana-appindicator exports it: registered by its object path, without
    /// `ItemIsMenu`, a tooltip, or `Activate`, and with a dbusmenu.
    pub(super) struct AyatanaItem {
        pub(super) calls: Calls,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl AyatanaItem {
        #[zbus(property(emits_changed_signal = "false"))]
        fn id(&self) -> String {
            "ayatana-fake".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn category(&self) -> String {
            "ApplicationStatus".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn status(&self) -> String {
            "Active".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn icon_name(&self) -> String {
            "indicator-icon".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn icon_theme_path(&self) -> String {
            "/opt/fake/icons".into()
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn menu(&self) -> OwnedObjectPath {
            path(&format!("{AYATANA_PATH}/Menu"))
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn x_ayatana_label(&self) -> String {
            "42%".into()
        }

        fn secondary_activate(&self, x: i32, y: i32) {
            self.calls.record(format!("SecondaryActivate {x} {y}"));
        }

        /// libappindicator answers it with an error.
        fn context_menu(&self, x: i32, y: i32) -> zbus::fdo::Result<()> {
            self.calls.record(format!("ContextMenu {x} {y}"));
            Err(zbus::fdo::Error::NotSupported("no ContextMenu".into()))
        }
    }

    /// A dbusmenu as libdbusmenu exports it.
    pub(super) struct FakeMenu {
        pub(super) layout: Arc<Mutex<Layout>>,
        pub(super) calls: Calls,
        /// `GetLayout` and `AboutToShow` are recorded and never answered.
        pub(super) hangs: bool,
    }

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl FakeMenu {
        async fn get_layout(
            &self,
            parent: i32,
            depth: i32,
            _properties: Vec<String>,
        ) -> (u32, Layout) {
            self.calls.record(format!("GetLayout {parent} {depth}"));
            if self.hangs {
                std::future::pending::<()>().await;
            }
            let layout = self.layout.lock().unwrap();
            let copy = (
                layout.0,
                layout
                    .1
                    .iter()
                    .map(|(name, value)| (name.clone(), value.try_clone().unwrap()))
                    .collect(),
                layout
                    .2
                    .iter()
                    .map(|child| child.try_clone().unwrap())
                    .collect(),
            );
            (1, copy)
        }

        async fn about_to_show(&self, id: i32) -> bool {
            self.calls.record(format!("AboutToShow {id}"));
            if self.hangs {
                std::future::pending::<()>().await;
            }
            false
        }

        fn event(&self, id: i32, event: String, _data: OwnedVariant, _timestamp: u32) {
            self.calls.record(format!("Event {id} {event}"));
        }
    }

    /// A dbusmenu that sends the children of the root as structs `(ia{sv}av)`, not as variants,
    /// as some VPN clients do.
    pub(super) struct StructMenu {
        pub(super) layout: StructLayout,
        pub(super) calls: Calls,
    }

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl StructMenu {
        fn get_layout(
            &self,
            parent: i32,
            depth: i32,
            _properties: Vec<String>,
        ) -> (u32, StructLayout) {
            self.calls.record(format!("GetLayout {parent} {depth}"));
            (1, self.layout.clone())
        }

        fn about_to_show(&self, id: i32) -> bool {
            self.calls.record(format!("AboutToShow {id}"));
            false
        }

        fn event(&self, id: i32, event: String, _data: OwnedVariant, _timestamp: u32) {
            self.calls.record(format!("Event {id} {event}"));
        }
    }

    /// Another watcher, which lists items and records the hosts that register.
    pub(super) struct OtherWatcher {
        pub(super) items: Arc<Mutex<Vec<String>>>,
        pub(super) hosts: Calls,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
    impl OtherWatcher {
        fn register_status_notifier_host(&self, service: String) {
            self.hosts.record(service);
        }

        fn register_status_notifier_item(&self, service: String) {
            self.items.lock().unwrap().push(service);
        }

        #[zbus(property(emits_changed_signal = "false"))]
        fn registered_status_notifier_items(&self) -> Vec<String> {
            self.items.lock().unwrap().clone()
        }
    }
}

use fakes::{AyatanaItem, FakeMenu, KdeItem, OtherWatcher, StructMenu};

/// A fake application with its own connection to the bus.
struct App {
    connection: Connection,
    properties: Arc<Mutex<Properties>>,
    calls: CallLog,
    /// What it registers with.
    service: String,
    /// Where its item is.
    path: String,
}

impl App {
    /// A KDE-style item, at `/StatusNotifierItem` on a well-known name of its own.
    async fn kde(bus: &PrivateBus, number: u32, properties: Properties) -> Self {
        Self::kde_with_menu(bus, number, properties, None).await
    }

    async fn kde_with_menu(
        bus: &PrivateBus,
        number: u32,
        properties: Properties,
        menu: Option<Arc<Mutex<Layout>>>,
    ) -> Self {
        Self::kde_with_menu_that(bus, number, properties, menu, false).await
    }

    /// A KDE-style item whose menu answers nothing when `hangs`.
    async fn kde_with_menu_that(
        bus: &PrivateBus,
        number: u32,
        mut properties: Properties,
        menu: Option<Arc<Mutex<Layout>>>,
        hangs: bool,
    ) -> Self {
        let (sender, calls) = calls();
        let name = format!("org.kde.StatusNotifierItem-{}-{number}", std::process::id());
        if menu.is_some() {
            properties.menu = path("/MenuBar");
        }
        let properties = Arc::new(Mutex::new(properties));
        let mut builder = zbus::connection::Builder::address(bus.address.as_str())
            .name(name.as_str())
            .serve_at(
                "/StatusNotifierItem",
                KdeItem {
                    properties: Arc::clone(&properties),
                    calls: sender.clone(),
                },
            );
        if let Some(layout) = menu {
            builder = builder.serve_at(
                "/MenuBar",
                FakeMenu {
                    layout,
                    calls: sender,
                    hangs,
                },
            );
        }
        let connection = builder.build().await.unwrap();
        Self {
            connection,
            properties,
            calls,
            service: name,
            path: "/StatusNotifierItem".into(),
        }
    }

    /// A libappindicator-style item, registered by its path on the unique name.
    async fn ayatana(bus: &PrivateBus, layout: Arc<Mutex<Layout>>) -> Self {
        Self::ayatana_with_menu(bus, |calls| FakeMenu {
            layout,
            calls,
            hangs: false,
        })
        .await
    }

    /// [`ayatana`](Self::ayatana) with the dbusmenu `menu` makes.
    async fn ayatana_with_menu<M: zbus::object_server::Interface>(
        bus: &PrivateBus,
        menu: impl FnOnce(Calls) -> M,
    ) -> Self {
        let (sender, calls) = calls();
        let connection = zbus::connection::Builder::address(bus.address.as_str())
            .serve_at(
                AYATANA_PATH,
                AyatanaItem {
                    calls: sender.clone(),
                },
            )
            .serve_at(format!("{AYATANA_PATH}/Menu"), menu(sender))
            .build()
            .await
            .unwrap();
        Self {
            connection,
            properties: Arc::default(),
            calls,
            service: AYATANA_PATH.into(),
            path: AYATANA_PATH.into(),
        }
    }

    /// The key the tray lists it under.
    fn key(&self) -> ItemKey {
        if self.service.starts_with('/') {
            ItemKey(format!(
                "{}{}",
                self.connection.unique_name().unwrap(),
                self.service
            ))
        } else {
            ItemKey(format!("{}{}", self.service, self.path))
        }
    }

    async fn register(&self) {
        self.connection
            .call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &(self.service.as_str(),),
            )
            .await
            .unwrap();
    }

    fn change(&self, change: impl FnOnce(&mut Properties)) {
        change(&mut self.properties.lock().unwrap());
    }

    async fn emit<B>(&self, path: &str, interface: &str, signal: &str, body: &B)
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        self.connection
            .emit_signal(None::<&str>, path, interface, signal, body)
            .await
            .unwrap();
    }
}

/// The watcher's properties, as an application reads them.
async fn watcher_property(connection: &Connection, name: &str) -> OwnedVariant {
    connection
        .call_method(
            Some(WATCHER),
            WATCHER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(WATCHER, name),
        )
        .await
        .unwrap()
        .body()
        .deserialize()
        .unwrap()
}

async fn registered_items(connection: &Connection) -> Vec<String> {
    watcher_property(connection, "RegisteredStatusNotifierItems")
        .await
        .try_into()
        .unwrap()
}

async fn owner(connection: &Connection, name: &str) -> Option<String> {
    connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(name,),
        )
        .await
        .ok()
        .map(|reply| reply.body().deserialize().unwrap())
}

/// The watcher's signals, as hosts receive them.
struct WatcherSignals(zbus::MessageStream);

impl WatcherSignals {
    async fn subscribe(connection: &Connection) -> Self {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(WATCHER)
            .interface(WATCHER)
            .build()
            .unwrap();
        Self(
            zbus::MessageStream::for_match_rule(rule, connection, None)
                .await
                .unwrap(),
        )
    }

    /// The next signal with its argument, if it has one.
    async fn next(&mut self) -> (String, Option<String>) {
        use futures_core::Stream;
        let message = timeout(
            PATIENCE,
            std::future::poll_fn(|context| std::pin::Pin::new(&mut self.0).poll_next(context)),
        )
        .await
        .expect("no signal came")
        .unwrap()
        .unwrap();
        let member = message.header().member().unwrap().to_string();
        let argument = message.body().deserialize::<String>().ok();
        (member, argument)
    }
}
/// The property reads on the bus, seen by a monitor: `Get` and `GetAll` calls to the item.
struct Monitor {
    stream: zbus::MessageStream,
    _connection: Connection,
}

impl Monitor {
    async fn start(bus: &PrivateBus) -> Self {
        let connection = connect(bus).await;
        connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Monitoring"),
                "BecomeMonitor",
                &(
                    vec!["type='method_call',interface='org.freedesktop.DBus.Properties'"],
                    0_u32,
                ),
            )
            .await
            .unwrap();
        Self {
            stream: zbus::MessageStream::from(&connection),
            _connection: connection,
        }
    }

    /// The reads of the item's interface so far, as `Get Title` and `GetAll`, in the bus's order. A
    /// call to the bus itself, made after them, comes after them in the monitor too, so waiting
    /// for it waits for all of them.
    async fn reads(&mut self, bus: &PrivateBus) -> Vec<String> {
        use futures_core::Stream;
        let probe = connect(bus).await;
        // the reply isn't of interest, the call is the marker
        drop(
            probe
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus.Properties"),
                    "GetAll",
                    &("org.atria.Marker",),
                )
                .await,
        );
        let mut reads = Vec::new();
        timeout(PATIENCE, async {
            loop {
                let message = std::future::poll_fn(|context| {
                    std::pin::Pin::new(&mut self.stream).poll_next(context)
                })
                .await
                .unwrap()
                .unwrap();
                let header = message.header();
                if header
                    .destination()
                    .is_some_and(|destination| destination.as_str() == "org.freedesktop.DBus")
                {
                    return;
                }
                let body = message.body();
                match header.member().map(zbus::names::MemberName::as_str) {
                    Some("Get") => {
                        let (interface, property): (String, String) = body.deserialize().unwrap();
                        if interface == ITEM {
                            reads.push(format!("Get {property}"));
                        }
                    }
                    Some("GetAll") => {
                        let (interface,): (String,) = body.deserialize().unwrap();
                        if interface == ITEM {
                            reads.push("GetAll".to_owned());
                        }
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the monitor saw the marker");
        reads
    }
}

fn activate(key: &ItemKey, x: i32, y: i32) -> Activate {
    Activate {
        item_id: key.0.clone(),
        x: x.into(),
        y: y.into(),
    }
}

#[tokio::test]
async fn an_item_registered_by_name_is_read_and_leaves_with_its_owner() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let host = connect(&bus).await;
        let mut signals = WatcherSignals::subscribe(&host).await;

        let app = App::kde(
            &bus,
            1,
            Properties {
                icon_pixmap: vec![pixmap(16, [0xff, 1, 2, 3]), pixmap(48, [0x80, 4, 5, 6])],
                ..Properties::default()
            },
        )
        .await;
        app.register().await;
        let key = app.key();
        let item = item(&mut running, &key).await;

        assert_eq!(key.0, format!("{}/StatusNotifierItem", app.service));
        assert_eq!(item.id, "fake");
        assert_eq!(item.category, Category::Communications);
        assert_eq!(item.title, "Fake");
        assert_eq!(item.status, Status::Active);
        assert_eq!(
            (item.tooltip.title.as_str(), item.tooltip.text.as_str()),
            ("Fake", "A fake item")
        );
        let icon = item.icon.unwrap();
        assert_eq!(icon.name, "fake-icon");
        let pixels = icon.pixels.unwrap();
        // the smallest at least 32 pixels big, converted to RGBA with the alpha premultiplied
        assert_eq!(pixels.width(), 48);
        assert_eq!(pixels.rgba().get(..4), Some(&[2, 3, 3, 0x80][..]));
        assert_eq!(item.attention_icon, None);
        assert!(!item.has_menu && !item.item_is_menu);
        assert!(
            menu_in(&state_of(&running), &key).entries.is_empty(),
            "an item without a menu has no entries"
        );

        assert_eq!(
            signals.next().await,
            ("StatusNotifierItemRegistered".into(), Some(key.0.clone()))
        );
        assert_eq!(registered_items(&host).await, std::slice::from_ref(&key.0));
        assert!(
            bool::try_from(watcher_property(&host, "IsStatusNotifierHostRegistered").await)
                .unwrap()
        );
        assert_eq!(
            i32::try_from(watcher_property(&host, "ProtocolVersion").await).unwrap(),
            0
        );

        // registering again changes nothing
        app.register().await;
        app.connection.close().await.unwrap();
        until(&mut running.snapshot, |state| state.items.is_empty()).await;
        assert_eq!(
            signals.next().await,
            ("StatusNotifierItemUnregistered".into(), Some(key.0))
        );
        assert_eq!(registered_items(&host).await, Vec::<String>::new());
        running.shutdown().await;
    })
    .await;
}

/// Waits until the menu of `key` has been read and returns its entries.
async fn menu_read(running: &mut Running, key: &ItemKey) -> TrayMenuRow {
    let state = until(&mut running.snapshot, |state| {
        let menu = menu_in(state, key);
        !menu.entries.is_empty()
    })
    .await;
    menu_in(&state, key)
}

#[tokio::test]
async fn a_menu_that_sends_its_children_as_structs_shows_its_entries() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let label = |text: &'static str| {
            HashMap::from([(
                "label".to_owned(),
                OwnedVariant::try_from(Variant::from(text)).unwrap(),
            )])
        };
        let layout = (
            0,
            HashMap::new(),
            vec![(1, label("Open"), vec![]), (2, label("Quit"), vec![])],
        );
        let app = App::ayatana_with_menu(&bus, |calls| StructMenu { layout, calls }).await;
        app.register().await;
        let key = app.key();
        item(&mut running, &key).await;
        running.mailbox.demand(reading());

        let menu = menu_read(&mut running, &key).await;
        let labels: Vec<_> = menu
            .entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(labels, ["Open", "Quit"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_menu_over_the_byte_cap_closes_and_other_menus_keep_working() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        // a label of 9 MiB: the layout is over the cap of 8 MiB
        let label = Variant::from("x".repeat(9 << 20));
        let heavy = Arc::new(Mutex::new(entry(
            0,
            &[],
            vec![entry(1, &[("label", label)], vec![])],
        )));
        let mut big = App::kde_with_menu(&bus, 1, Properties::default(), Some(heavy)).await;
        let layout = Arc::new(Mutex::new(menu_layout("Open")));
        let small = App::kde_with_menu(&bus, 2, Properties::default(), Some(layout)).await;
        big.register().await;
        small.register().await;
        let (big_key, small_key) = (big.key(), small.key());
        item(&mut running, &big_key).await;
        item(&mut running, &small_key).await;
        running.mailbox.demand(reading());

        assert_eq!(
            menu_read(&mut running, &small_key).await.entries[0].label,
            "Open"
        );
        while big.calls.next().await != "GetLayout 0 -1" {}
        let read = timeout(
            Duration::from_secs(2),
            until(&mut running.snapshot, |state| {
                !menu_in(state, &big_key).entries.is_empty()
            }),
        )
        .await;
        assert!(read.is_err(), "a menu over the cap was read");
        assert_eq!(
            menu_in(&state_of(&running), &big_key),
            TrayMenuRow::default()
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_item_registered_by_path_like_libappindicator_gets_no_menu_from_activate_and_one_when_asked_about()
 {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let mut app = App::ayatana(&bus, Arc::new(Mutex::new(menu_layout("_Open")))).await;
        app.register().await;
        let key = app.key();
        let item = item(&mut running, &key).await;

        assert!(key.0.starts_with(":1."), "{key}");
        assert!(key.0.ends_with(AYATANA_PATH), "{key}");
        assert_eq!(item.id, "ayatana-fake");
        assert_eq!(item.icon.unwrap().name, "indicator-icon");
        assert_eq!(
            item.icon_theme_path.unwrap().to_str(),
            Some("/opt/fake/icons")
        );
        assert_eq!(item.tooltip.text, "");
        assert!(item.has_menu && !item.item_is_menu);

        // it has no Activate, and a menu is the config's to show: the window that clicked is told,
        // and no ContextMenu goes to the item
        running.mailbox.act(activate(&key, 0, 0));
        assert_eq!(
            running.event::<MenuRequested>().await,
            MenuRequested {
                item_id: key.0.clone()
            }
        );
        assert_eq!(app.calls.until_quiet().await, Vec::<String>::new());
        running.no_event().await;

        running.mailbox.demand(reading());
        let menu = menu_read(&mut running, &key).await;
        assert_eq!(menu.entries[0].label, "Open");
        assert_eq!(
            app.calls.until_quiet().await,
            ["AboutToShow 0", "GetLayout 0 -1"]
        );

        running.mailbox.act(SecondaryActivate {
            item_id: key.0,
            x: Length(1.0),
            y: Length(2.0),
        });
        assert_eq!(app.calls.next().await, "SecondaryActivate 1 2");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_item_that_refuses_activate_and_has_no_dbusmenu_gets_context_menu() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let mut app = App::kde(
            &bus,
            1,
            Properties {
                activate_refused: true,
                ..Properties::default()
            },
        )
        .await;
        app.register().await;
        let key = app.key();
        item(&mut running, &key).await;
        app.calls.until_quiet().await;

        running.mailbox.act(activate(&key, 5, 6));
        assert_eq!(app.calls.next().await, "Activate 5 6");
        assert_eq!(app.calls.next().await, "ContextMenu 5 6");
        running.no_event().await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn announced_changes_are_read_again_and_only_what_they_announce() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let mut app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        let key = app.key();
        item(&mut running, &key).await;
        assert_eq!(app.calls.until_quiet().await, ["Get Title"]);

        app.change(|properties| {
            properties.icon_name = String::new();
            properties.icon_pixmap = vec![pixmap(32, [0xff, 9, 9, 9])];
            // not announced, so not read
            properties.title = "Changed".into();
        });
        for _ in 0..10 {
            app.emit(&app.path, ITEM, "NewIcon", &()).await;
        }
        let state = until(&mut running.snapshot, |state| {
            state
                .items
                .first()
                .is_some_and(|item| item.icon.as_ref().is_some_and(|icon| icon.name.is_empty()))
        })
        .await;
        let item = &state.items[0];
        assert_eq!(
            item.icon
                .as_ref()
                .unwrap()
                .pixels
                .as_ref()
                .unwrap()
                .rgba()
                .get(..4),
            Some(&[9, 9, 9, 0xff][..])
        );
        assert_eq!(item.title, "Fake");
        assert_eq!(app.calls.until_quiet().await, Vec::<String>::new());

        app.change(|properties| properties.status = "NeedsAttention".into());
        app.emit(&app.path, ITEM, "NewStatus", &("NeedsAttention",))
            .await;
        until(&mut running.snapshot, |state| {
            state
                .items
                .first()
                .is_some_and(|item| item.status == Status::NeedsAttention)
        })
        .await;
        // the signal carries the status: no read of it
        assert_eq!(app.calls.until_quiet().await, Vec::<String>::new());

        app.emit(&app.path, ITEM, "NewTitle", &()).await;
        until(&mut running.snapshot, |state| {
            state
                .items
                .first()
                .is_some_and(|item| item.title == "Changed")
        })
        .await;
        assert_eq!(app.calls.until_quiet().await, ["Get Title"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn while_the_items_are_read_every_menu_is_current_before_one_is_asked_for() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let layout = Arc::new(Mutex::new(menu_layout("Open")));
        let mut app =
            App::kde_with_menu(&bus, 1, Properties::default(), Some(Arc::clone(&layout))).await;
        app.register().await;
        let key = app.key();
        item(&mut running, &key).await;
        // nothing reads the items: the menu stays unread
        assert_eq!(app.calls.until_quiet().await, ["Get Title"]);

        running.mailbox.demand(reading());
        assert_eq!(
            app.calls.until_quiet().await,
            ["AboutToShow 0", "GetLayout 0 -1"]
        );
        // a right click finds the whole menu in the state it reads, and asks for nothing
        assert_eq!(menu_read(&mut running, &key).await.entries[0].label, "Open");

        // an update is read without anyone asking
        *layout.lock().unwrap() = menu_layout("Open _File");
        app.emit("/MenuBar", MENU, "LayoutUpdated", &(2_u32, 0_i32))
            .await;
        until(&mut running.snapshot, |state| {
            menu_in(state, &key)
                .entries
                .first()
                .is_some_and(|entry| entry.label == "Open File")
        })
        .await;
        assert_eq!(app.calls.until_quiet().await, ["GetLayout 0 -1"]);

        // nobody reads the items any more: the menu is closed
        running.mailbox.demand(watching());
        running.settled().await;
        assert_eq!(menu_in(&state_of(&running), &key), TrayMenuRow::default());
        app.emit("/MenuBar", MENU, "LayoutUpdated", &(3_u32, 0_i32))
            .await;
        assert_eq!(app.calls.until_quiet().await, Vec::<String>::new());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_item_that_goes_passive_and_drops_its_object_stays_passive() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        let key = app.key();
        item(&mut running, &key).await;

        // libappindicator's dispose: the status goes Passive and the object goes with it, so the
        // `Get` that follows the signal is answered with an error
        app.emit(&app.path, ITEM, "NewStatus", &("Passive",)).await;
        app.connection
            .object_server()
            .remove::<KdeItem, _>("/StatusNotifierItem")
            .await
            .unwrap();
        until(&mut running.snapshot, |state| {
            state
                .items
                .first()
                .is_some_and(|item| item.status == Status::Passive)
        })
        .await;
        timeout(QUIET, async {
            loop {
                running.snapshot.changed().await.unwrap();
                assert_eq!(state_of(&running).items[0].status, Status::Passive);
            }
        })
        .await
        .unwrap_err();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_new_title_costs_one_get_and_no_get_all() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        let key = app.key();
        item(&mut running, &key).await;

        let mut monitor = Monitor::start(&bus).await;
        app.change(|properties| properties.title = "Changed".into());
        app.emit(&app.path, ITEM, "NewTitle", &()).await;
        until(&mut running.snapshot, |state| {
            state
                .items
                .first()
                .is_some_and(|item| item.title == "Changed")
        })
        .await;
        assert_eq!(monitor.reads(&bus).await, ["Get Title"]);

        // a signal that names three properties costs those three, the pixmap one typed `Get`
        app.change(|properties| properties.icon_name = "other-icon".into());
        app.emit(&app.path, ITEM, "NewIcon", &()).await;
        until(&mut running.snapshot, |state| {
            state.items.first().is_some_and(|item| {
                item.icon
                    .as_ref()
                    .is_some_and(|icon| icon.name == "other-icon")
            })
        })
        .await;
        // the pixmap is read typed, outside the mirror, so the order across the two isn't fixed
        let mut reads = monitor.reads(&bus).await;
        reads.sort();
        assert_eq!(
            reads,
            ["Get IconName", "Get IconPixmap", "Get IconThemePath"]
        );

        // the tooltip is read typed, outside the mirror: one `Get`
        app.change(|properties| properties.tooltip.3 = "Changed text".into());
        app.emit(&app.path, ITEM, "NewToolTip", &()).await;
        until(&mut running.snapshot, |state| {
            state
                .items
                .first()
                .is_some_and(|item| item.tooltip.text == "Changed text")
        })
        .await;
        assert_eq!(monitor.reads(&bus).await, ["Get ToolTip"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn actions_reach_the_item() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let mut app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        let key = app.key();
        item(&mut running, &key).await;
        app.calls.until_quiet().await;

        running.mailbox.act(activate(&key, 3, 4));
        running.mailbox.act(SecondaryActivate {
            item_id: key.0.clone(),
            x: Length(5.0),
            y: Length(6.0),
        });
        running.mailbox.act(Scroll {
            item_id: key.0.clone(),
            steps: 2,
            orientation: Orientation::Horizontal,
        });
        running.mailbox.act(ContextMenu {
            item_id: key.0.clone(),
            x: Length(7.0),
            y: Length(8.0),
        });
        running.mailbox.act(activate(
            &ItemKey("org.example.Gone/StatusNotifierItem".into()),
            0,
            0,
        ));
        let mut received = app.calls.until_quiet().await;
        // each call is a task of its own: they may arrive in any order
        received.sort();
        assert_eq!(
            received,
            [
                "Activate 3 4",
                "ContextMenu 7 8",
                "Scroll -2 horizontal",
                "SecondaryActivate 5 6"
            ]
        );

        // an item that is only a menu, and has no dbusmenu, gets ContextMenu for a click
        app.change(|properties| properties.item_is_menu = true);
        app.emit(&app.path, ITEM, "NewMenu", &()).await;
        until(&mut running.snapshot, |state| {
            state.items.first().is_some_and(|item| item.item_is_menu)
        })
        .await;
        running.mailbox.act(activate(&key, 1, 1));
        assert_eq!(app.calls.next().await, "ContextMenu 1 1");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn activating_an_item_that_only_offers_its_menu_asks_the_config_to_show_it_and_sends_no_activate()
 {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let layout = Arc::new(Mutex::new(menu_layout("_Open")));
        let properties = Properties {
            item_is_menu: true,
            ..Properties::default()
        };
        let mut app = App::kde_with_menu(&bus, 1, properties, Some(layout)).await;
        app.register().await;
        let key = app.key();
        assert!(item(&mut running, &key).await.item_is_menu);
        app.calls.until_quiet().await;

        running.mailbox.act(activate(&key, 0, 0));
        assert_eq!(
            running.event::<MenuRequested>().await,
            MenuRequested {
                item_id: key.0.clone()
            }
        );
        assert_eq!(app.calls.until_quiet().await, Vec::<String>::new());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_menu_is_read_while_asked_for_follows_updates_and_takes_clicks() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let layout = Arc::new(Mutex::new(menu_layout("_Open")));
        let mut app =
            App::kde_with_menu(&bus, 1, Properties::default(), Some(Arc::clone(&layout))).await;
        app.register().await;
        let key = app.key();
        assert!(item(&mut running, &key).await.has_menu);
        // not read until a window reads the items
        assert_eq!(app.calls.until_quiet().await, ["Get Title"]);
        assert_eq!(menu_in(&state_of(&running), &key), TrayMenuRow::default());

        running.mailbox.demand(reading());
        let menu = menu_read(&mut running, &key).await;
        assert!(
            !menu_in(&state_of(&running), &key).entries.is_empty(),
            "a menu that was read has its entries"
        );
        assert_eq!(
            app.calls.until_quiet().await,
            ["AboutToShow 0", "GetLayout 0 -1"]
        );
        let rows: Vec<_> = menu
            .entries
            .iter()
            .map(|entry| (entry.id, entry.parent_id, entry.depth, entry.label.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (1, 0, 0, "Open"),
                (2, 0, 0, ""),
                (3, 0, 0, "More"),
                (4, 3, 1, "Mute")
            ]
        );
        assert_eq!(menu.entries[1].kind, MenuEntryKind::Separator);
        assert!(menu.entries[2].submenu_offered);
        assert_eq!(menu.entries[3].toggle, ToggleKind::Checkmark);
        assert_eq!(menu.entries[3].toggle_state, ToggleState::On);

        *layout.lock().unwrap() = menu_layout("Open _File");
        app.emit("/MenuBar", MENU, "LayoutUpdated", &(2_u32, 0_i32))
            .await;
        until(&mut running.snapshot, |state| {
            menu_in(state, &key)
                .entries
                .first()
                .is_some_and(|e| e.label == "Open File")
        })
        .await;
        assert_eq!(app.calls.until_quiet().await, ["GetLayout 0 -1"]);

        running.mailbox.act(MenuAboutToShow {
            item_id: key.0.clone(),
            entry_id: 3,
        });
        assert_eq!(app.calls.next().await, "AboutToShow 3");
        running.mailbox.act(MenuClicked {
            item_id: key.0.clone(),
            entry_id: 1,
        });
        assert_eq!(app.calls.next().await, "Event 1 clicked");

        // closed: not followed any more, and a click is dropped
        running.mailbox.demand(watching());
        running.settled().await;
        app.emit("/MenuBar", MENU, "LayoutUpdated", &(3_u32, 0_i32))
            .await;
        running.mailbox.act(MenuClicked {
            item_id: key.0,
            entry_id: 1,
        });
        assert_eq!(app.calls.until_quiet().await, Vec::<String>::new());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_item_whose_menu_never_answers_holds_up_no_other_item() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let layout = Arc::new(Mutex::new(menu_layout("_Open")));
        let mut hung = App::kde_with_menu_that(
            &bus,
            1,
            Properties::default(),
            Some(Arc::clone(&layout)),
            true,
        )
        .await;
        let mut fine =
            App::kde_with_menu(&bus, 2, Properties::default(), Some(Arc::clone(&layout))).await;
        hung.register().await;
        fine.register().await;
        let (hung_key, fine_key) = (hung.key(), fine.key());
        item(&mut running, &hung_key).await;
        item(&mut running, &fine_key).await;

        running.mailbox.demand(reading());
        assert!(hung.calls.next().await.starts_with("Get"));
        // well inside the 5 s the hung read is given
        timeout(Duration::from_secs(2), menu_read(&mut running, &fine_key))
            .await
            .expect("the other item's menu waited for the hung one");
        running.mailbox.act(MenuClicked {
            item_id: fine_key.0,
            entry_id: 1,
        });
        let mut clicked = false;
        while !clicked {
            clicked = fine.calls.next().await == "Event 1 clicked";
        }
        assert_eq!(*running.availability.borrow(), Availability::Available);
        timeout(Duration::from_secs(2), running.shutdown())
            .await
            .expect("the stop waited for the hung read");
        drop(hung);
    })
    .await;
}

#[tokio::test]
async fn with_another_watcher_the_service_is_its_host_until_it_leaves() {
    local(async {
        let bus = PrivateBus::start();
        let first = App::kde(&bus, 1, Properties::default()).await;
        let (hosts_sender, mut hosts) = calls();
        let items = Arc::new(Mutex::new(vec![first.key().0]));
        let watcher = zbus::connection::Builder::address(bus.address.as_str())
            .name(WATCHER)
            .serve_at(
                WATCHER_PATH,
                OtherWatcher {
                    items: Arc::clone(&items),
                    hosts: hosts_sender,
                },
            )
            .build()
            .await
            .unwrap();

        let mut running = start(&bus);
        running.reach(&Availability::Available).await;
        let host = hosts.next().await;
        assert!(host.starts_with("org.kde.StatusNotifierHost-"), "{host}");
        let client = connect(&bus).await;
        assert!(owner(&client, &host).await.is_some());
        item(&mut running, &first.key()).await;

        // announced by the other watcher, in the form it lists them
        let second = App::kde(&bus, 2, Properties::default()).await;
        let announce = |signal: &'static str, key: ItemKey| {
            let watcher = watcher.clone();
            async move {
                watcher
                    .emit_signal(
                        None::<&str>,
                        WATCHER_PATH,
                        WATCHER,
                        signal,
                        &(key.0.as_str(),),
                    )
                    .await
                    .unwrap();
            }
        };
        announce("StatusNotifierItemRegistered", second.key()).await;
        item(&mut running, &second.key()).await;
        announce("StatusNotifierItemUnregistered", second.key()).await;
        until(&mut running.snapshot, |state| {
            state.items.iter().all(|item| item.key != second.key())
        })
        .await;

        // the other watcher leaves: the service takes the name and keeps the items it has
        watcher.close().await.unwrap();
        timeout(PATIENCE, async {
            while registered_items_or_none(&client).await != Some(vec![first.key().0]) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the service never took the watcher's name");
        let third = App::kde(&bus, 3, Properties::default()).await;
        third.register().await;
        let state = until(&mut running.snapshot, |state| {
            state.items.iter().any(|item| item.key == third.key())
        })
        .await;
        let keys: Vec<_> = state.items.iter().map(|item| item.key.clone()).collect();
        assert_eq!(keys, [first.key(), third.key()]);
        running.shutdown().await;
    })
    .await;
}

async fn registered_items_or_none(connection: &Connection) -> Option<Vec<String>> {
    let reply = connection
        .call_method(
            Some(WATCHER),
            WATCHER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(WATCHER, "RegisteredStatusNotifierItems"),
        )
        .await
        .ok()?;
    let value: OwnedVariant = reply.body().deserialize().ok()?;
    value.try_into().ok()
}

#[tokio::test]
async fn an_item_whose_name_has_no_owner_isnt_registered() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let client = connect(&bus).await;
        client
            .call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &("org.example.Nobody",),
            )
            .await
            .unwrap();
        let refused = client
            .call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &("not a bus name",),
            )
            .await;
        assert!(refused.is_err());

        let app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        let state = until(&mut running.snapshot, |state| !state.items.is_empty()).await;
        assert_eq!(state.items.len(), 1);
        assert_eq!(registered_items(&client).await, [app.key().0]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_bus_going_away_is_retried_and_items_register_again() {
    local(async {
        let mut bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        item(&mut running, &app.key()).await;

        bus.stop();
        running.until_unavailable().await;
        bus.restart();
        hosted(&mut running, &bus).await;
        // a fresh run: nothing registered on the new bus yet
        until(&mut running.snapshot, |state| state.items.is_empty()).await;

        let again = App::kde(&bus, 2, Properties::default()).await;
        again.register().await;
        item(&mut running, &again.key()).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_watcher_is_served_only_while_it_is_placed() {
    local(async {
        let bus = PrivateBus::start();
        let client = connect(&bus).await;
        // not placed: the name is never requested
        let mut running = Running::start(TrayConfig::new(bus.address.clone(), ICON_SIZE));
        running.reach(&Availability::Available).await;
        running.settled().await;
        assert_eq!(owner(&client, WATCHER).await, None);

        running.mailbox.demand(watching());
        hosted(&mut running, &bus).await;
        let app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        item(&mut running, &app.key()).await;

        // unplaced: the items go and the name is released
        running.mailbox.demand(Demand::default());
        until(&mut running.snapshot, |state| state.items.is_empty()).await;
        timeout(PATIENCE, async {
            while owner(&client, WATCHER).await.is_some() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the watcher's name was never released");

        // placed again: the item registers anew
        running.mailbox.demand(watching());
        hosted(&mut running, &bus).await;
        let again = App::kde(&bus, 2, Properties::default()).await;
        again.register().await;
        item(&mut running, &again.key()).await;
        assert_eq!(registered_items(&client).await, [again.key().0]);
        running.shutdown().await;
    })
    .await;
}

/// A `/proc` in which this process, which the fake items run in, is or isn't in a sandbox.
fn proc_with_sandbox(dir: &tempfile::TempDir, sandboxed: bool) -> std::path::PathBuf {
    let proc = dir.path().join("proc");
    let root = proc.join(std::process::id().to_string()).join("root");
    std::fs::create_dir_all(&root).unwrap();
    if sandboxed {
        std::fs::write(root.join(".flatpak-info"), "[Application]\n").unwrap();
    }
    proc
}

fn started_with_proc(bus: &PrivateBus, dir: &tempfile::TempDir, sandboxed: bool) -> Running {
    started(
        TrayConfig::new(bus.address.clone(), ICON_SIZE)
            .with_proc(proc_with_sandbox(dir, sandboxed)),
    )
}

fn red_png(dir: &tempfile::TempDir, name: &str) -> String {
    let path = dir.path().join(name);
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
        .save(&path)
        .unwrap();
    path.display().to_string()
}

async fn app_named(bus: &PrivateBus, number: u32, icon_name: String) -> App {
    let app = App::kde(
        bus,
        number,
        Properties {
            icon_name,
            ..Properties::default()
        },
    )
    .await;
    app.register().await;
    app
}

#[tokio::test]
async fn an_unsandboxed_items_icon_file_is_loaded_into_its_pixels() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let mut running = started_with_proc(&bus, &dir, false);
        hosted(&mut running, &bus).await;
        let path = red_png(&dir, "a b.png");
        let by_path = app_named(&bus, 1, path.clone()).await;
        let by_url = app_named(&bus, 2, format!("file://{}", path.replace(' ', "%20"))).await;

        for app in [&by_path, &by_url] {
            let key = app.key();
            let state = until(&mut running.snapshot, |state| {
                state.items.iter().any(|item| {
                    item.key == key && item.icon.as_ref().is_some_and(|i| i.pixels.is_some())
                })
            })
            .await;
            let icon = state
                .items
                .iter()
                .find(|item| item.key == key)
                .and_then(|item| item.icon.clone())
                .unwrap();
            let pixels = icon.pixels.unwrap();
            assert_eq!((pixels.width(), pixels.height()), (8, 8));
            assert_eq!(pixels.rgba().get(..4), Some(&[255, 0, 0, 255][..]));
            assert!(icon.name.starts_with('/') || icon.name.starts_with("file://"));
        }
        running.shutdown().await;
    })
    .await;
}

async fn app_in_theme_path(bus: &PrivateBus, number: u32, theme_path: &std::path::Path) -> App {
    let app = App::kde(
        bus,
        number,
        Properties {
            icon_name: "x".into(),
            icon_theme_path: theme_path.display().to_string(),
            ..Properties::default()
        },
    )
    .await;
    app.register().await;
    app
}

fn png_at(path: &std::path::Path, rgba: [u8; 4]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba(rgba))
        .save(path)
        .unwrap();
}

#[tokio::test]
async fn an_icon_name_is_looked_up_in_the_items_theme_path() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let mut running = started_with_proc(&bus, &dir, false);
        hosted(&mut running, &bus).await;
        let sized = dir.path().join("sized");
        png_at(&sized.join("hicolor/22x22/apps/x.png"), [255, 0, 0, 255]);
        // farther from the service's size than 22x22, so it must lose
        png_at(&sized.join("hicolor/512x512/apps/x.png"), [0, 0, 255, 255]);
        let flat = dir.path().join("flat");
        png_at(&flat.join("x.png"), [0, 255, 0, 255]);
        let in_hicolor = app_in_theme_path(&bus, 1, &sized).await;
        let in_flat = app_in_theme_path(&bus, 2, &flat).await;

        for (app, color) in [
            (&in_hicolor, [255, 0, 0, 255]),
            (&in_flat, [0, 255, 0, 255]),
        ] {
            let key = app.key();
            let state = until(&mut running.snapshot, |state| {
                state.items.iter().any(|item| {
                    item.key == key && item.icon.as_ref().is_some_and(|i| i.pixels.is_some())
                })
            })
            .await;
            let icon = state
                .items
                .iter()
                .find(|item| item.key == key)
                .and_then(|item| item.icon.clone())
                .unwrap();
            assert_eq!(icon.name, "x");
            assert_eq!(icon.pixels.unwrap().rgba().get(..4), Some(&color[..]));
        }
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_sandboxed_items_theme_path_is_not_opened() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let mut running = started_with_proc(&bus, &dir, true);
        hosted(&mut running, &bus).await;
        let icons = dir.path().join("icons");
        png_at(&icons.join("x.png"), [255, 0, 0, 255]);
        let app = app_in_theme_path(&bus, 1, &icons).await;
        let key = app.key();
        item(&mut running, &key).await;
        tokio::time::sleep(QUIET).await;
        let shown = item(&mut running, &key).await;
        assert!(shown.icon.unwrap().pixels.is_none());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_theme_path_that_does_not_exist_gives_no_pixels() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let mut running = started_with_proc(&bus, &dir, false);
        hosted(&mut running, &bus).await;
        let app = app_in_theme_path(&bus, 1, &dir.path().join("missing")).await;
        let key = app.key();
        item(&mut running, &key).await;
        tokio::time::sleep(QUIET).await;
        let shown = item(&mut running, &key).await;
        assert_eq!(shown.icon.as_ref().unwrap().name, "x");
        assert!(shown.icon.unwrap().pixels.is_none());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_sandboxed_items_icon_file_is_not_opened() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let mut running = started_with_proc(&bus, &dir, true);
        hosted(&mut running, &bus).await;
        let app = app_named(&bus, 1, red_png(&dir, "a.png")).await;
        let key = app.key();
        item(&mut running, &key).await;
        tokio::time::sleep(QUIET).await;
        let shown = item(&mut running, &key).await;
        assert!(shown.icon.unwrap().pixels.is_none());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_icon_file_that_is_no_regular_file_or_too_big_gives_no_pixels_and_holds_nothing_up() {
    local(async {
        let bus = PrivateBus::start();
        let dir = tempfile::TempDir::new().unwrap();
        let mut running = started_with_proc(&bus, &dir, false);
        hosted(&mut running, &bus).await;

        let pipe = dir.path().join("pipe.png");
        atria_pictures::files::fifo(&pipe).unwrap();
        let big = dir.path().join("big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(atria_pictures::files::RASTER_CAP + 1)
            .unwrap();
        let mut refused = Vec::new();
        for (number, name) in [
            (1, pipe.display().to_string()),
            (2, big.display().to_string()),
            (3, dir.path().display().to_string()),
        ] {
            refused.push(app_named(&bus, number, name).await);
        }
        // the item after them is loaded: nothing waited on the pipe
        let good = app_named(&bus, 4, red_png(&dir, "good.png")).await;
        let state = until(&mut running.snapshot, |state| {
            state.items.iter().any(|item| {
                item.key == good.key() && item.icon.as_ref().is_some_and(|i| i.pixels.is_some())
            })
        })
        .await;
        for app in &refused {
            let shown = state
                .items
                .iter()
                .find(|item| item.key == app.key())
                .unwrap();
            assert!(shown.icon.as_ref().unwrap().pixels.is_none());
        }
        running.shutdown().await;
    })
    .await;
}

/// More registrations than zbus queues for the object server (64) and fewer than the bus allows a
/// client to have pending (128), sent at once: each makes the run ask the bus, whose replies the
/// connection can't read while the watcher waits for room in the run's queue.
#[tokio::test]
async fn a_burst_of_registrations_is_answered_and_the_service_keeps_working() {
    local(async {
        const CALLS: usize = 120;
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let client = connect(&bus).await;

        let mut calls = tokio::task::JoinSet::new();
        for index in 0..CALLS {
            let connection = client.clone();
            calls.spawn(async move {
                connection
                    .call_method(
                        Some(WATCHER),
                        WATCHER_PATH,
                        Some(WATCHER),
                        "RegisterStatusNotifierItem",
                        &(format!("org.example.Nobody{index}"),),
                    )
                    .await
                    .is_ok()
            });
        }
        let answered = timeout(PATIENCE, async {
            let mut answered = 0;
            while calls.join_next().await.is_some() {
                answered += 1;
            }
            answered
        })
        .await
        .expect("every registration of the burst is answered");
        assert_eq!(answered, CALLS);

        // the service may still be answering what was queued; a registration it has no room for
        // is refused
        let app = App::kde(&bus, 1, Properties::default()).await;
        timeout(PATIENCE, async {
            loop {
                let registered = client
                    .call_method(
                        Some(WATCHER),
                        WATCHER_PATH,
                        Some(WATCHER),
                        "RegisterStatusNotifierItem",
                        &(app.service.as_str(),),
                    )
                    .await;
                if registered.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a registration is taken once the burst is done");
        item(&mut running, &app.key()).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_pixmap_over_the_byte_cap_is_refused_and_a_large_one_is_shrunk() {
    local(async {
        let bus = PrivateBus::start();
        // a cap of 1 MiB instead of 8: the fake's zbus builds a variant per byte, which for 16 MB
        // took longer than the 5 s an item has to answer on a slow machine
        let mut running =
            started(TrayConfig::new(bus.address.clone(), ICON_SIZE).with_pixmap_cap(1 << 20));
        hosted(&mut running, &bus).await;

        // 1.4 MB of pixels, over the cap, which are never read into pixmaps
        let huge = App::kde(
            &bus,
            1,
            Properties {
                icon_pixmap: vec![pixmap(600, [0xff, 1, 2, 3])],
                ..Properties::default()
            },
        )
        .await;
        huge.register().await;
        let shown = item(&mut running, &huge.key()).await;
        assert_eq!(shown.icon.unwrap().pixels, None);

        // 640 kB: kept, at 256 pixels
        let large = App::kde(
            &bus,
            2,
            Properties {
                icon_pixmap: vec![pixmap(400, [0xff, 4, 5, 6])],
                ..Properties::default()
            },
        )
        .await;
        large.register().await;
        let pixels = item(&mut running, &large.key())
            .await
            .icon
            .unwrap()
            .pixels
            .unwrap();
        assert_eq!((pixels.width(), pixels.height()), (256, 256));
        assert_eq!(pixels.rgba().get(..4), Some(&[4, 5, 6, 0xff][..]));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_connection_registers_a_bounded_number_of_items() {
    local(async {
        const ASKED: usize = 20;
        const KEPT: usize = 16;
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;

        let (sender, _calls) = calls();
        let mut builder = zbus::connection::Builder::address(bus.address.as_str());
        for index in 0..ASKED {
            builder = builder.serve_at(
                format!("/Item{index}"),
                KdeItem {
                    properties: Arc::default(),
                    calls: sender.clone(),
                },
            );
        }
        let app = builder.build().await.unwrap();
        for index in 0..ASKED {
            app.call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &(format!("/Item{index}"),),
            )
            .await
            .unwrap();
        }
        until(&mut running.snapshot, |state| state.items.len() == KEPT).await;
        // what is over the cap doesn't show up late
        tokio::time::sleep(QUIET).await;
        assert_eq!(registered_items(&app).await.len(), KEPT);
        let state = until(&mut running.snapshot, |_| true).await;
        assert_eq!(state.items.len(), KEPT);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_burst_of_icon_signals_costs_a_few_pixmap_reads() {
    local(async {
        const SIGNALS: usize = 40;
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let app = App::kde(&bus, 1, Properties::default()).await;
        app.register().await;
        item(&mut running, &app.key()).await;

        let mut monitor = Monitor::start(&bus).await;
        app.change(|properties| properties.icon_name = "last-icon".into());
        for _ in 0..SIGNALS {
            app.emit(&app.path, ITEM, "NewIcon", &()).await;
        }
        until(&mut running.snapshot, |state| {
            state.items.first().is_some_and(|item| {
                item.icon
                    .as_ref()
                    .is_some_and(|icon| icon.name == "last-icon")
            })
        })
        .await;
        let pixmap_reads = monitor
            .reads(&bus)
            .await
            .iter()
            .filter(|read| *read == "Get IconPixmap")
            .count();
        assert!((1..=3).contains(&pixmap_reads), "{pixmap_reads} reads");
        running.shutdown().await;
    })
    .await;
}
#[tokio::test]
async fn the_blocking_jobs_of_an_items_pixmaps_count_for_the_tray() {
    alone(async {
        let jobs = || {
            atria_core::service_metrics()
                .into_iter()
                .find(|metrics| metrics.name == "tray")
                .map_or(0, |metrics| metrics.jobs)
        };
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        hosted(&mut running, &bus).await;
        let before = jobs();
        let app = App::kde(
            &bus,
            1,
            Properties {
                icon_pixmap: vec![pixmap(64, [0xff, 1, 2, 3])],
                ..Properties::default()
            },
        )
        .await;
        app.register().await;
        item(&mut running, &app.key()).await;
        // the replies are deserialized on the blocking pool; a job counts once it ends, which
        // can be after the item shows
        let counted = timeout(PATIENCE, async {
            while jobs() <= before {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(counted.is_ok(), "no blocking job counted for the tray");
        running.shutdown().await;
    })
    .await;
}
