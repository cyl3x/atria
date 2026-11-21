//! The property mirror against a private `dbus-daemon`: the first read, a `PropertiesChanged`
//! applied without a `GetAll`, an invalidated property that costs one, a signal for an object
//! nobody follows, other signals handed back, and a hung peer that leaves the others served; an
//! object manager's objects listed, added with their properties and removed; and a property filter
//! that drops a change before it wakes anybody; and a targeted read that applies the names that
//! answer and leaves the one that errors missing. A monitor connection counts the `GetAll` calls the
//! mirror makes. Nothing reaches the real buses.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use atria_dbus::{Bus, Changes, Mirror};
use tokio::time::timeout;
use zbus::fdo::ObjectManager;
use zbus::names::UniqueName;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, MessageStream, ObjectPath, interface};

mod common;
use atria_test_support::PrivateBus;
use common::{PATIENCE, serve, unique};

const THING: &str = "org.atria.Test.Thing";
const PATH: &str = "/org/atria/Test/Thing";
const OTHER_PATH: &str = "/org/atria/Test/Other";
const ROOT: &str = "/org/atria/Test";

/// What a daemon serves: `Value` is sent with its changes, `Lazy` only invalidated.
struct Thing {
    value: u32,
    lazy: u32,
    chatter: u32,
}

#[interface(name = "org.atria.Test.Thing")]
impl Thing {
    #[zbus(property)]
    fn value(&self) -> u32 {
        self.value
    }

    #[zbus(property(emits_changed_signal = "invalidates"))]
    fn lazy(&self) -> u32 {
        self.lazy
    }

    #[zbus(property)]
    fn chatter(&self) -> u32 {
        self.chatter
    }

    #[zbus(signal)]
    async fn pinged(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// A daemon that changes without a signal: `Moving` follows what the test sets, `Fickle` errors once
/// `broken` is set.
struct Silent {
    moving: Arc<AtomicU32>,
    steady: u32,
    broken: Arc<AtomicBool>,
}

#[interface(name = "org.atria.Test.Thing")]
impl Silent {
    #[zbus(property(emits_changed_signal = "false"))]
    fn moving(&self) -> u32 {
        self.moving.load(Ordering::SeqCst)
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn steady(&self) -> u32 {
        self.steady
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn fickle(&self) -> zbus::fdo::Result<u32> {
        if self.broken.load(Ordering::SeqCst) {
            Err(zbus::fdo::Error::Failed("gone".into()))
        } else {
            Ok(1)
        }
    }
}

/// A peer whose `GetAll` never answers.
struct Hung;

#[interface(name = "org.atria.Test.Thing")]
impl Hung {
    #[zbus(property)]
    async fn value(&self) -> u32 {
        std::future::pending().await
    }
}

async fn serve_thing(address: &str, name: &str, paths: &[&str]) -> Connection {
    let connection = serve(address, name).await;
    for path in paths {
        let thing = Thing {
            value: 1,
            lazy: 1,
            chatter: 1,
        };
        connection.object_server().at(*path, thing).await.unwrap();
    }
    connection
}

fn path(path: &str) -> ObjectPath<'_> {
    ObjectPath::try_from(path).unwrap()
}

fn owner(connection: &Connection) -> UniqueName<'static> {
    UniqueName::try_from(unique(connection)).unwrap()
}

/// Counts `GetAll` calls on the bus: a monitor sees every call, in the bus's order.
struct Monitor {
    stream: MessageStream,
    _connection: Connection,
}

impl Monitor {
    async fn start(address: &str) -> Self {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .unwrap();
        connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Monitoring"),
                "BecomeMonitor",
                &(vec!["type='method_call',member='GetAll'"], 0_u32),
            )
            .await
            .unwrap();
        Self {
            stream: MessageStream::from(&connection),
            _connection: connection,
        }
    }

    /// The `GetAll` calls so far. A call to the bus itself, sent after them, comes after them in
    /// the monitor too, so waiting for it waits for all of them.
    async fn get_alls(&mut self, probe: &Connection) -> usize {
        use futures_core::Stream;
        use std::future::poll_fn;
        use std::pin::Pin;
        use std::task::Poll;

        let marker = probe
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &("org.atria.Marker",),
            )
            .await;
        drop(marker);
        let mut count = 0;
        timeout(PATIENCE, async {
            loop {
                let message =
                    poll_fn(
                        |context| match Pin::new(&mut self.stream).poll_next(context) {
                            Poll::Ready(message) => Poll::Ready(message),
                            Poll::Pending => Poll::Pending,
                        },
                    )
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
                // the bus's own signals and replies to the monitor reach it too
                if header
                    .member()
                    .is_some_and(|member| member.as_str() == "GetAll")
                {
                    count += 1;
                }
            }
        })
        .await
        .expect("the monitor saw the marker");
        count
    }
}

async fn changed(mirror: &mut Mirror) -> Changes {
    timeout(PATIENCE, std::future::poll_fn(|cx| mirror.poll_changed(cx)))
        .await
        .expect("the mirror changed")
        .unwrap()
}

async fn settle(mirror: &mut Mirror) -> Changes {
    timeout(PATIENCE, mirror.settle())
        .await
        .expect("the mirror settled")
        .unwrap()
}

#[tokio::test]
async fn the_first_read_fills_the_object() {
    let bus = PrivateBus::start();
    let daemon = serve_thing(&bus.address, "org.atria.Test.A", &[PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader);

    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    assert!(
        mirror.get(&daemon_owner, &path(PATH), THING).is_none(),
        "not before the read"
    );
    assert!(mirror.objects(&daemon_owner, THING).next().is_none());
    assert!(!mirror.settled());

    let changes = settle(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    assert!(mirror.settled());
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(1));
    assert_eq!(props.get::<String>("Value"), None);
    assert_eq!(props.get::<u32>("Nope"), None);
    let listed: Vec<_> = mirror
        .objects(&daemon_owner, THING)
        .map(|(path, _props)| path.as_str().to_owned())
        .collect();
    assert_eq!(listed, [PATH]);
}

#[tokio::test]
async fn a_changed_value_is_applied_without_a_read_and_an_invalidated_one_costs_one() {
    let bus = PrivateBus::start();
    let daemon = serve_thing(&bus.address, "org.atria.Test.B", &[PATH, OTHER_PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut monitor = Monitor::start(&bus.address).await;
    let mut mirror = Mirror::new(&reader);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;
    assert_eq!(monitor.get_alls(&reader.connection().clone()).await, 1);

    // a change of an object nobody follows, then of the followed one
    let server = daemon.object_server();
    let other = server.interface::<_, Thing>(OTHER_PATH).await.unwrap();
    other.get_mut().await.value = 9;
    other
        .get()
        .await
        .value_changed(other.signal_emitter())
        .await
        .unwrap();
    let thing = server.interface::<_, Thing>(PATH).await.unwrap();
    thing.get_mut().await.value = 5;
    thing
        .get()
        .await
        .value_changed(thing.signal_emitter())
        .await
        .unwrap();
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    let key = changes.objects.iter().next().unwrap();
    assert_eq!(key.path.as_str(), PATH);
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(5));
    assert_eq!(monitor.get_alls(reader.connection()).await, 0);

    // an invalidated property: the signal carries no value, one read follows
    thing.get_mut().await.lazy = 7;
    thing
        .get()
        .await
        .lazy_invalidate(thing.signal_emitter())
        .await
        .unwrap();
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Lazy"), Some(7));
    assert_eq!(monitor.get_alls(reader.connection()).await, 1);
}

#[tokio::test]
async fn other_signals_of_a_followed_owner_come_back_in_order() {
    let bus = PrivateBus::start();
    let daemon = serve_thing(&bus.address, "org.atria.Test.C", &[PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;

    let thing = daemon
        .object_server()
        .interface::<_, Thing>(PATH)
        .await
        .unwrap();
    Thing::pinged(thing.signal_emitter()).await.unwrap();
    Thing::pinged(thing.signal_emitter()).await.unwrap();
    let mut signals = Vec::new();
    while signals.len() < 2 {
        let changes = changed(&mut mirror).await;
        assert!(changes.objects.is_empty());
        signals.extend(changes.signals);
    }
    let members: Vec<_> = signals
        .iter()
        .map(|signal| signal.header().member().unwrap().to_string())
        .collect();
    assert_eq!(members, ["Pinged", "Pinged"]);
}

#[tokio::test]
async fn a_hung_peer_times_out_and_the_others_are_served() {
    let bus = PrivateBus::start();
    let good = serve_thing(&bus.address, "org.atria.Test.D", &[PATH]).await;
    let hung = serve(&bus.address, "org.atria.Test.Hung").await;
    hung.object_server().at(PATH, Hung).await.unwrap();
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader).with_read_timeout(Duration::from_millis(600));
    let (good_owner, hung_owner) = (owner(&good), owner(&hung));
    mirror.track(&hung_owner, &path(PATH), THING).await.unwrap();
    mirror.track(&good_owner, &path(PATH), THING).await.unwrap();

    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    assert!(!mirror.settled(), "the hung read is still out");
    assert!(mirror.get(&good_owner, &path(PATH), THING).is_some());

    settle(&mut mirror).await;
    assert!(mirror.settled());
    assert!(mirror.get(&hung_owner, &path(PATH), THING).is_none());
    assert!(mirror.get(&good_owner, &path(PATH), THING).is_some());
}

#[tokio::test]
async fn forgetting_an_owner_drops_its_objects() {
    let bus = PrivateBus::start();
    let daemon = serve_thing(&bus.address, "org.atria.Test.E", &[PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;
    mirror.forget(&daemon_owner);
    assert!(mirror.get(&daemon_owner, &path(PATH), THING).is_none());
    assert_eq!(mirror.objects(&daemon_owner, THING).count(), 0);
}

/// A daemon whose objects are listed by an object manager at `ROOT`.
async fn serve_managed(address: &str, name: &str, paths: &[&str]) -> Connection {
    let connection = serve(address, name).await;
    connection
        .object_server()
        .at(ROOT, ObjectManager)
        .await
        .unwrap();
    for path in paths {
        let thing = Thing {
            value: 1,
            lazy: 1,
            chatter: 1,
        };
        connection.object_server().at(*path, thing).await.unwrap();
    }
    connection
}

#[tokio::test]
async fn an_object_manager_lists_its_objects_and_announces_the_rest() {
    let bus = PrivateBus::start();
    let daemon = serve_managed(&bus.address, "org.atria.Test.F", &[PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut monitor = Monitor::start(&bus.address).await;
    let mut mirror = Mirror::new(&reader);

    mirror
        .manage(&daemon_owner, &path(ROOT), &[THING])
        .await
        .unwrap();
    assert!(!mirror.settled(), "the listing is in flight");
    let changes = settle(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    assert!(changes.signals.is_empty());
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(1));
    // only the interface asked for is kept
    assert!(
        mirror
            .get(&daemon_owner, &path(PATH), "org.freedesktop.DBus.Peer")
            .is_none()
    );

    // an object that appears comes with its properties: no read follows
    daemon
        .object_server()
        .at(
            OTHER_PATH,
            Thing {
                value: 7,
                lazy: 1,
                chatter: 1,
            },
        )
        .await
        .unwrap();
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    assert_eq!(
        changes.objects.iter().next().unwrap().path.as_str(),
        OTHER_PATH
    );
    assert!(
        changes.signals.is_empty(),
        "the manager's signals are the mirror's"
    );
    let props = mirror.get(&daemon_owner, &path(OTHER_PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(7));
    assert_eq!(mirror.objects(&daemon_owner, THING).count(), 2);
    assert_eq!(monitor.get_alls(reader.connection()).await, 0);

    // a signal that isn't the manager's or a kept interface's property change wakes nobody
    let thing = daemon
        .object_server()
        .interface::<_, Thing>(PATH)
        .await
        .unwrap();
    Thing::pinged(thing.signal_emitter()).await.unwrap();

    // one that goes is dropped, and says so
    daemon
        .object_server()
        .remove::<Thing, _>(OTHER_PATH)
        .await
        .unwrap();
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    assert!(changes.signals.is_empty());
    assert!(
        mirror
            .get(&daemon_owner, &path(OTHER_PATH), THING)
            .is_none()
    );
    assert_eq!(mirror.objects(&daemon_owner, THING).count(), 1);

    // the last one going keeps the manager followed
    daemon
        .object_server()
        .remove::<Thing, _>(PATH)
        .await
        .unwrap();
    changed(&mut mirror).await;
    assert_eq!(mirror.objects(&daemon_owner, THING).count(), 0);
    daemon
        .object_server()
        .at(
            PATH,
            Thing {
                value: 3,
                lazy: 1,
                chatter: 1,
            },
        )
        .await
        .unwrap();
    changed(&mut mirror).await;
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(3));
}

#[tokio::test]
async fn a_filtered_property_changes_nothing_and_costs_nothing() {
    let bus = PrivateBus::start();
    let daemon = serve_thing(&bus.address, "org.atria.Test.G", &[PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut monitor = Monitor::start(&bus.address).await;
    let mut mirror = Mirror::new(&reader);
    mirror.filter(THING, &["Value"]);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;
    assert_eq!(monitor.get_alls(reader.connection()).await, 1);
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(1));
    assert_eq!(
        props.get::<u32>("Chatter"),
        None,
        "a property that isn't kept isn't stored"
    );

    // a changed value and an invalidation of properties that aren't kept, then a signal that is
    // handed back: it is the first thing the mirror reports
    let thing = daemon
        .object_server()
        .interface::<_, Thing>(PATH)
        .await
        .unwrap();
    thing.get_mut().await.chatter = 9;
    thing
        .get()
        .await
        .chatter_changed(thing.signal_emitter())
        .await
        .unwrap();
    thing.get_mut().await.lazy = 9;
    thing
        .get()
        .await
        .lazy_invalidate(thing.signal_emitter())
        .await
        .unwrap();
    Thing::pinged(thing.signal_emitter()).await.unwrap();
    let changes = changed(&mut mirror).await;
    assert!(changes.objects.is_empty());
    assert_eq!(changes.signals.len(), 1);
    assert_eq!(monitor.get_alls(reader.connection()).await, 0);

    // a property that is kept is reported
    thing.get_mut().await.value = 4;
    thing
        .get()
        .await
        .value_changed(thing.signal_emitter())
        .await
        .unwrap();
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(4));
    assert_eq!(props.get::<u32>("Chatter"), None);
}

fn wanted(paths: &[&str]) -> Vec<(zbus::OwnedObjectPath, &'static str)> {
    paths
        .iter()
        .map(|each| (path(each).into(), THING))
        .collect()
}

#[tokio::test]
async fn a_wanted_set_grows_and_shrinks_and_an_untracked_object_costs_no_read() {
    let bus = PrivateBus::start();
    let daemon = serve_thing(&bus.address, "org.atria.Test.H", &[PATH, OTHER_PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut monitor = Monitor::start(&bus.address).await;
    let mut mirror = Mirror::new(&reader);
    let server = daemon.object_server();
    let thing = server.interface::<_, Thing>(PATH).await.unwrap();
    let other = server.interface::<_, Thing>(OTHER_PATH).await.unwrap();

    mirror.retain(&daemon_owner, wanted(&[PATH])).await.unwrap();
    settle(&mut mirror).await;
    assert_eq!(monitor.get_alls(reader.connection()).await, 1);
    assert!(
        mirror
            .get(&daemon_owner, &path(OTHER_PATH), THING)
            .is_none()
    );

    // growing reads only the new object
    mirror
        .retain(&daemon_owner, wanted(&[PATH, OTHER_PATH]))
        .await
        .unwrap();
    settle(&mut mirror).await;
    assert_eq!(monitor.get_alls(reader.connection()).await, 1);
    assert_eq!(mirror.objects(&daemon_owner, THING).count(), 2);

    // the same set again does nothing
    mirror
        .retain(&daemon_owner, wanted(&[OTHER_PATH, PATH]))
        .await
        .unwrap();
    assert!(mirror.settled());
    assert_eq!(monitor.get_alls(reader.connection()).await, 0);

    // shrinking drops the object, and its signals cost nothing
    mirror.retain(&daemon_owner, wanted(&[PATH])).await.unwrap();
    assert!(
        mirror
            .get(&daemon_owner, &path(OTHER_PATH), THING)
            .is_none()
    );
    other.get_mut().await.lazy = 4;
    other
        .get()
        .await
        .lazy_invalidate(other.signal_emitter())
        .await
        .unwrap();
    thing.get_mut().await.value = 6;
    thing
        .get()
        .await
        .value_changed(thing.signal_emitter())
        .await
        .unwrap();
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    assert_eq!(monitor.get_alls(reader.connection()).await, 0);

    // an empty set ends the owner's subscription, and a later set subscribes again
    mirror.retain(&daemon_owner, wanted(&[])).await.unwrap();
    assert_eq!(mirror.objects(&daemon_owner, THING).count(), 0);
    mirror
        .retain(&daemon_owner, wanted(&[OTHER_PATH]))
        .await
        .unwrap();
    settle(&mut mirror).await;
    let props = mirror.get(&daemon_owner, &path(OTHER_PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Value"), Some(1));
}

#[tokio::test]
async fn a_targeted_read_applies_the_names_that_answer_and_leaves_the_one_that_errors_missing() {
    let bus = PrivateBus::start();
    let daemon = serve(&bus.address, "org.atria.Test.Silent").await;
    let (moving, broken) = (
        Arc::new(AtomicU32::new(1)),
        Arc::new(AtomicBool::new(false)),
    );
    daemon
        .object_server()
        .at(
            PATH,
            Silent {
                moving: Arc::clone(&moving),
                steady: 1,
                broken: Arc::clone(&broken),
            },
        )
        .await
        .unwrap();
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut monitor = Monitor::start(&bus.address).await;
    let mut mirror = Mirror::new(&reader);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;
    assert_eq!(monitor.get_alls(reader.connection()).await, 1);
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Fickle"), Some(1));

    moving.store(7, Ordering::SeqCst);
    broken.store(true, Ordering::SeqCst);
    // asked twice: the second batch waits for the first round of `Get` calls and is read after it
    mirror.refresh_some(&daemon_owner, &path(PATH), THING, &["Moving", "Fickle"]);
    mirror.refresh_some(&daemon_owner, &path(PATH), THING, &["Moving"]);
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    settle(&mut mirror).await;
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Moving"), Some(7));
    assert_eq!(props.get::<u32>("Steady"), Some(1));
    assert_eq!(
        props.get::<u32>("Fickle"),
        None,
        "the error leaves it missing"
    );
    assert_eq!(monitor.get_alls(reader.connection()).await, 0);

    // an object nobody follows costs nothing
    mirror.refresh_some(&daemon_owner, &path(OTHER_PATH), THING, &["Moving"]);
    assert!(mirror.settled());
}

async fn change_value(daemon: &Connection, path: &str, value: u32) {
    let thing = daemon
        .object_server()
        .interface::<_, Thing>(path)
        .await
        .unwrap();
    thing.get_mut().await.value = value;
    thing
        .get()
        .await
        .value_changed(thing.signal_emitter())
        .await
        .unwrap();
}

/// A peer that serves a byte array of its own size and a number: what an app can send.
struct Blobby {
    blob: Vec<u8>,
    small: u32,
    label: String,
}

#[interface(name = "org.atria.Test.Thing")]
impl Blobby {
    #[zbus(property)]
    fn blob(&self) -> Vec<u8> {
        self.blob.clone()
    }

    #[zbus(property)]
    fn small(&self) -> u32 {
        self.small
    }

    #[zbus(property)]
    fn label(&self) -> String {
        self.label.clone()
    }

    #[zbus(property)]
    fn variants(&self) -> Vec<zbus::Variant<'static>> {
        vec![self.small.into(), 2_u8.into()]
    }
}

const BODY_LIMIT: usize = 64 * 1024;

async fn serve_blobby(address: &str, name: &str, size: usize) -> Connection {
    let connection = serve(address, name).await;
    let blobby = Blobby {
        blob: vec![7; size],
        small: 5,
        label: "short".into(),
    };
    connection.object_server().at(PATH, blobby).await.unwrap();
    connection
}

#[tokio::test]
async fn a_capped_mirror_fails_a_read_over_the_limit_and_keeps_a_container_it_steps_over() {
    let bus = PrivateBus::start();
    let big = serve_blobby(&bus.address, "org.atria.Test.Big", 4 * BODY_LIMIT).await;
    let small = serve_blobby(&bus.address, "org.atria.Test.Small", 16).await;
    let (big_owner, small_owner) = (owner(&big), owner(&small));
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader);
    mirror.cap_bodies(BODY_LIMIT);

    mirror.track(&big_owner, &path(PATH), THING).await.unwrap();
    mirror
        .track(&small_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;

    assert!(
        mirror.get(&big_owner, &path(PATH), THING).is_none(),
        "a reply over the limit is a failed read"
    );
    let props = mirror.get(&small_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Small"), Some(5));
    assert_eq!(
        props.get::<Vec<u8>>("Blob"),
        None,
        "a byte array is a container"
    );
    assert!(props.get::<Vec<zbus::OwnedVariant>>("Variants").is_none());
}

#[tokio::test]
async fn a_capped_mirror_drops_a_signal_over_the_limit() {
    let bus = PrivateBus::start();
    let daemon = serve_blobby(&bus.address, "org.atria.Test.Grows", 16).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader);
    mirror.cap_bodies(BODY_LIMIT);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;

    let blobby = daemon
        .object_server()
        .interface::<_, Blobby>(PATH)
        .await
        .unwrap();
    blobby.get_mut().await.label = "x".repeat(4 * BODY_LIMIT);
    blobby
        .get()
        .await
        .label_changed(blobby.signal_emitter())
        .await
        .unwrap();
    // the dropped signal is followed by one that is kept, which arrives after it
    blobby.get_mut().await.small = 9;
    blobby
        .get()
        .await
        .small_changed(blobby.signal_emitter())
        .await
        .unwrap();
    let changes = changed(&mut mirror).await;
    assert_eq!(changes.objects.len(), 1);
    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(props.get::<u32>("Small"), Some(9));
    assert_eq!(props.get::<String>("Label").as_deref(), Some("short"));
}

#[tokio::test]
async fn an_uncapped_mirror_keeps_a_large_byte_array() {
    let bus = PrivateBus::start();
    let daemon = serve_blobby(&bus.address, "org.atria.Test.Daemon", 4 * BODY_LIMIT).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;

    let props = mirror.get(&daemon_owner, &path(PATH), THING).unwrap();
    assert_eq!(
        props.get::<Vec<u8>>("Blob").map(|blob| blob.len()),
        Some(4 * BODY_LIMIT)
    );
}

/// A waker that counts how often it is woken, and lets a test wait for the next wake.
#[derive(Default)]
struct Wakes(tokio::sync::Notify);

impl std::task::Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

#[tokio::test]
async fn a_change_wakes_the_polled_mirror_with_no_other_event() {
    let bus = PrivateBus::start();
    let daemon = serve_thing(&bus.address, "org.atria.Test.W", &[PATH]).await;
    let daemon_owner = owner(&daemon);
    let reader = Bus::connect(&bus.address).await.unwrap();
    let mut mirror = Mirror::new(&reader);
    mirror
        .track(&daemon_owner, &path(PATH), THING)
        .await
        .unwrap();
    settle(&mut mirror).await;

    let wake_log = Arc::new(Wakes::default());
    let waker = std::task::Waker::from(Arc::clone(&wake_log));
    let mut context = std::task::Context::from_waker(&waker);
    assert!(mirror.poll_changed(&mut context).is_pending());

    change_value(&daemon, PATH, 9).await;
    timeout(PATIENCE, wake_log.0.notified())
        .await
        .expect("the signal woke the poll");
    let std::task::Poll::Ready(Ok(changes)) = mirror.poll_changed(&mut context) else {
        panic!("the woken poll had a change");
    };
    assert_eq!(changes.objects.len(), 1);
}

#[tokio::test]
async fn a_peer_that_answers_late_on_a_bounded_connection_is_slow_not_broken() {
    let bus = PrivateBus::start();
    let hung = serve(&bus.address, "org.atria.Test.Late").await;
    hung.object_server().at(PATH, Hung).await.unwrap();
    // the connection's own limit and the mirror's are the same, as in production
    let limit = Duration::from_millis(300);
    let connection = zbus::connection::Builder::address(bus.address.as_str())
        .method_timeout(limit)
        .build()
        .await
        .unwrap();
    let reader = Bus::from_connection(connection);
    let mut mirror = Mirror::new(&reader).with_read_timeout(limit);
    mirror
        .track(&owner(&hung), &path(PATH), THING)
        .await
        .unwrap();
    // an error here is `Error::Read`, which would end the service's run
    settle(&mut mirror).await;
    assert!(mirror.get(&owner(&hung), &path(PATH), THING).is_none());
}
