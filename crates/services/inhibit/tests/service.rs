//! The idle inhibition service on the actor runtime, on private `dbus-daemon`s: what a client
//! sees of `org.freedesktop.ScreenSaver` (cookies, both paths, a client that leaves, one that
//! undoes another's cookie), a name that another program owns, and logind's idle blocks from a
//! fake, which are followed only while a window reads them. Nothing reaches the real session or
//! system bus. Each test runs on a `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::assert_matches;
use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::thread;

use atria_core::actor::{Demand, DemandOf};

use atria_headless_fakes::logind::Logind;
use atria_inhibit::{
    Backends, IdleInhibitorServer, IdleView, Inhibit, InhibitConfig, InhibitState, Inhibitor,
    InhibitorSource,
};
use atria_test_support::{PrivateBus, until};
use tokio::task::LocalSet;
use zbus::Connection;
use zbus::fdo::RequestNameFlags;

const NAME: &str = "org.freedesktop.ScreenSaver";
const PATH: &str = "/org/freedesktop/ScreenSaver";
const OTHER_PATH: &str = "/ScreenSaver";

type Running = atria_test_support::Running<Inhibit>;

/// The account the tests run as, for the fake logind's holders.
const USER: u32 = 1000;

fn backends(session: &str, system: &PrivateBus) -> Backends {
    Backends {
        session_bus: session.to_owned(),
        system_bus: system.address.clone(),
        uid: USER,
        compositor: None,
    }
}

/// What a `Logic` window that places the server wants.
fn serving() -> DemandOf<Inhibit> {
    Demand::default().place(IdleInhibitorServer)
}

fn start(session: &PrivateBus, system: &PrivateBus) -> Running {
    let running = Running::start(InhibitConfig::new(backends(&session.address, system)));
    running.mailbox.demand(serving());
    running
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// The state the service published last.
fn published(running: &Running) -> InhibitState {
    (*running.snapshot.borrow().value).clone()
}

/// What a window that shows the inhibitors wants: logind's locks followed.
fn reading() -> DemandOf<Inhibit> {
    serving().read(IdleView::INHIBITORS)
}

async fn connect(bus: &PrivateBus) -> Connection {
    zbus::connection::Builder::address(bus.address.as_str())
        .build()
        .await
        .unwrap()
}

/// `Inhibit` as a client calls it; the cookie.
async fn inhibit(client: &Connection, path: &str, application: &str, reason: &str) -> u32 {
    client
        .call_method(
            Some(NAME),
            path,
            Some(NAME),
            "Inhibit",
            &(application, reason),
        )
        .await
        .unwrap()
        .body()
        .deserialize()
        .unwrap()
}

async fn un_inhibit(client: &Connection, cookie: u32) -> zbus::Result<()> {
    client
        .call_method(Some(NAME), PATH, Some(NAME), "UnInhibit", &(cookie,))
        .await
        .map(drop)
}

fn row(application: &str, reason: &str, source: InhibitorSource) -> Inhibitor {
    Inhibitor {
        application: application.to_owned(),
        reason: reason.to_owned(),
        source,
    }
}

fn screen_saver(application: &str, reason: &str) -> Inhibitor {
    row(application, reason, InhibitorSource::ScreenSaver)
}

/// What a service that owns the name shows while nothing inhibits.
fn nothing_held() -> InhibitState {
    InhibitState {
        serving: true,
        inhibitors_available: true,
        ..InhibitState::default()
    }
}

fn rows(state: &InhibitState) -> Vec<(&str, &str)> {
    state
        .inhibitors
        .iter()
        .map(|row| (row.application.as_str(), row.reason.as_str()))
        .collect()
}

/// A bus for logind's name to be missing from: the system bus the service is given when a test
/// has no fake.
fn no_logind() -> PrivateBus {
    PrivateBus::start()
}

/// The shared fake logind, serving the idle blocks and the session's `LockedHint` the test sets.
async fn fake_logind(bus: &PrivateBus) -> Logind {
    // the lines of the calls that change something are for other services' tests
    Logind::start(&bus.address, Logind::permissive())
        .await
        .unwrap()
        .0
}

#[tokio::test]
async fn a_client_inhibits_and_un_inhibits_through_either_path() {
    local(async {
        let (session, system) = (PrivateBus::start(), no_logind());
        let mut running = start(&session, &system);
        running.until_available().await;
        assert_eq!(published(&running), nothing_held());

        let client = connect(&session).await;
        let cookie = inhibit(&client, PATH, "mpv", "playing a video").await;
        assert_ne!(cookie, 0);
        let state = until(&mut running.snapshot, |state| !state.inhibitors.is_empty()).await;
        assert_eq!(state.inhibitors, [screen_saver("mpv", "playing a video")]);

        un_inhibit(&client, cookie).await.unwrap();
        until(&mut running.snapshot, |state| state.inhibitors.is_empty()).await;

        let cookie = inhibit(&client, OTHER_PATH, "firefox", "video").await;
        until(&mut running.snapshot, |state| {
            rows(state) == [("firefox", "video")]
        })
        .await;
        un_inhibit(&client, cookie).await.unwrap();
        until(&mut running.snapshot, |state| state.inhibitors.is_empty()).await;

        let active: bool = client
            .call_method(Some(NAME), PATH, Some(NAME), "GetActive", &())
            .await
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
        assert!(!active);
        running.shutdown().await;
    })
    .await;
}

async fn get_active(client: &Connection, path: &str) -> bool {
    client
        .call_method(Some(NAME), path, Some(NAME), "GetActive", &())
        .await
        .unwrap()
        .body()
        .deserialize()
        .unwrap()
}

/// The `ActiveChanged` signals of both paths, as a client that listens for them sees them.
async fn active_changes(client: &Connection) -> zbus::MessageStream {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(NAME)
        .member("ActiveChanged")
        .build()
        .unwrap();
    zbus::MessageStream::for_match_rule(rule, client, None)
        .await
        .unwrap()
}

/// The path and value of the next `ActiveChanged`.
async fn next_change(changes: &mut zbus::MessageStream) -> (String, bool) {
    let message = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        std::future::poll_fn(|cx| {
            futures_core::Stream::poll_next(std::pin::Pin::new(&mut *changes), cx)
        }),
    )
    .await
    .expect("no ActiveChanged")
    .unwrap()
    .unwrap();
    let path = message.header().path().unwrap().to_string();
    (path, message.body().deserialize().unwrap())
}

#[tokio::test]
async fn get_active_and_active_changed_follow_the_sessions_locked_hint() {
    local(async {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let logind = fake_logind(&system).await;
        let mut running = start(&session, &system);
        running.until_available().await;
        let client = connect(&session).await;
        let mut changes = active_changes(&client).await;
        assert!(!get_active(&client, PATH).await);

        logind.set_locked_hint(true).await;
        let mut paths = [
            next_change(&mut changes).await,
            next_change(&mut changes).await,
        ];
        paths.sort();
        assert_eq!(
            paths,
            [(OTHER_PATH.to_owned(), true), (PATH.to_owned(), true)]
        );
        assert!(get_active(&client, PATH).await);
        assert!(get_active(&client, OTHER_PATH).await);

        logind.set_locked_hint(false).await;
        assert!(!next_change(&mut changes).await.1);
        assert!(!next_change(&mut changes).await.1);
        assert!(!get_active(&client, PATH).await);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_client_that_leaves_the_bus_takes_its_inhibitors_with_it() {
    local(async {
        let (session, system) = (PrivateBus::start(), no_logind());
        let mut running = start(&session, &system);
        running.until_available().await;

        let leaver = connect(&session).await;
        let stayer = connect(&session).await;
        inhibit(&leaver, PATH, "crashing player", "video").await;
        inhibit(&leaver, PATH, "crashing player", "second window").await;
        inhibit(&stayer, PATH, "steady player", "music").await;
        until(&mut running.snapshot, |state| state.inhibitors.len() == 3).await;

        leaver.close().await.unwrap();
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() == 1).await;
        assert_eq!(rows(&state), [("steady player", "music")]);
        running.shutdown().await;
    })
    .await;
}

/// Calls are answered one at a time, so a client that sends many at once fills zbus's queue for
/// the object server; following a new sender must not need the serving connection's reader then.
#[tokio::test]
async fn every_call_of_clients_that_send_many_at_once_is_answered() {
    local(async {
        let (session, system) = (PrivateBus::start(), no_logind());
        let mut running = start(&session, &system);
        running.until_available().await;

        let mut calls = tokio::task::JoinSet::new();
        // kept, so that the clients stay on the bus with their inhibitors
        let mut clients = Vec::new();
        for client in 0..4 {
            let connection = connect(&session).await;
            clients.push(connection.clone());
            for call in 0..40 {
                let connection = connection.clone();
                calls.spawn(async move {
                    connection
                        .call_method(
                            Some(NAME),
                            PATH,
                            Some(NAME),
                            "Inhibit",
                            &(format!("client {client}"), format!("call {call}")),
                        )
                        .await
                });
            }
        }
        let answers = tokio::time::timeout(std::time::Duration::from_secs(30), calls.join_all())
            .await
            .expect("every call is answered");
        let mut held = 0;
        for answer in answers {
            match answer {
                Ok(_cookie) => held += 1,
                Err(zbus::Error::FDO(error))
                    if matches!(*error, zbus::fdo::Error::LimitsExceeded(_)) => {}
                Err(error) => panic!("{error:?}"),
            }
        }
        // each client up to its own cap
        assert_eq!(held, 4 * 32);
        until(&mut running.snapshot, |state| {
            state.inhibitors.len() == held
        })
        .await;
        drop(clients);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn two_clients_are_listed_newest_first_and_each_ends_its_own() {
    local(async {
        let (session, system) = (PrivateBus::start(), no_logind());
        let mut running = start(&session, &system);
        running.until_available().await;

        let (first, second) = (connect(&session).await, connect(&session).await);
        let old = inhibit(&first, PATH, "first", "a").await;
        let new = inhibit(&second, PATH, "second", "b").await;
        assert_ne!(old, new);
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() == 2).await;
        assert_eq!(rows(&state), [("second", "b"), ("first", "a")]);

        // another client's cookie isn't theirs to end
        let refused = un_inhibit(&second, old).await.unwrap_err();
        assert_matches!(refused, zbus::Error::FDO(_));
        assert_eq!(published(&running).inhibitors.len(), 2);

        un_inhibit(&first, old).await.unwrap();
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() == 1).await;
        assert_eq!(rows(&state), [("second", "b")]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_cookie_that_doesnt_exist_is_an_error_and_changes_nothing() {
    local(async {
        let (session, system) = (PrivateBus::start(), no_logind());
        let mut running = start(&session, &system);
        running.until_available().await;

        let client = connect(&session).await;
        let cookie = inhibit(&client, PATH, "mpv", "video").await;
        let refused = un_inhibit(&client, cookie.wrapping_add(1000))
            .await
            .unwrap_err();
        assert_matches!(refused, zbus::Error::FDO(_));
        assert_eq!(published(&running).inhibitors.len(), 1);

        un_inhibit(&client, cookie).await.unwrap();
        // a second end of the same cookie
        un_inhibit(&client, cookie).await.unwrap_err();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn another_program_owning_the_name_keeps_it_and_the_service_serves_when_it_leaves() {
    local(async {
        let (session, system) = (PrivateBus::start(), no_logind());
        let owner = connect(&session).await;
        owner
            .request_name_with_flags(NAME, RequestNameFlags::DO_NOT_QUEUE)
            .await
            .unwrap();
        let owner_name = owner.unique_name().unwrap().to_string();

        let mut running = start(&session, &system);
        running.until_available().await;
        assert!(!published(&running).serving);
        let owners: String = owner
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetNameOwner",
                &(NAME,),
            )
            .await
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
        assert_eq!(owners, owner_name, "the service took the name over");

        owner.release_name(NAME).await.unwrap();
        until(&mut running.snapshot, |state| state.serving).await;
        let client = connect(&session).await;
        inhibit(&client, PATH, "mpv", "video").await;
        until(&mut running.snapshot, |state| state.inhibitors.len() == 1).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn logind_idle_blocks_count_and_other_locks_dont() {
    local(async {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let logind = fake_logind(&system).await;
        logind
            .set_holders(&[("sleep", "ModemManager", "modem", "block")])
            .await;
        let mut running = start(&session, &system);
        running.mailbox.demand(reading());
        running.until_available().await;
        assert_eq!(published(&running), nothing_held());

        logind
            .set_holders(&[
                ("sleep", "ModemManager", "modem", "block"),
                ("idle", "Chromium", "playing a video", "block"),
                ("idle", "polite", "only delays", "delay"),
            ])
            .await;
        let state = until(&mut running.snapshot, |state| !state.inhibitors.is_empty()).await;
        assert_eq!(
            state.inhibitors,
            [row("Chromium", "playing a video", InhibitorSource::Logind)]
        );

        // the program's own inhibitor comes first: it is the newest
        let client = connect(&session).await;
        inhibit(&client, PATH, "mpv", "video").await;
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() == 2).await;
        assert_eq!(state.inhibitors[0], screen_saver("mpv", "video"));

        logind.set_holders(&[]).await;
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() == 1).await;
        assert_eq!(state.inhibitors, [screen_saver("mpv", "video")]);

        // later changes are followed as well, not only the first
        logind
            .set_holders(&[("sleep:idle", "Firefox", "a call", "block")])
            .await;
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() == 2).await;
        assert_eq!(
            state.inhibitors[1],
            row("Firefox", "a call", InhibitorSource::Logind)
        );
        logind.set_holders(&[]).await;
        until(&mut running.snapshot, |state| state.inhibitors.len() == 1).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_idle_block_that_logind_doesnt_list_is_one_logind_row() {
    local(async {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let logind = fake_logind(&system).await;
        let mut running = start(&session, &system);
        running.mailbox.demand(reading());
        running.until_available().await;

        // BlockInhibited says idle, ListInhibitors lists no one
        logind.set_holders(&[("idle", "", "", "hidden")]).await;
        let state = until(&mut running.snapshot, |state| !state.inhibitors.is_empty()).await;
        assert_eq!(
            state.inhibitors,
            [row("logind", "", InhibitorSource::Logind)]
        );

        logind.set_holders(&[]).await;
        until(&mut running.snapshot, |state| state.inhibitors.is_empty()).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn without_logind_the_service_still_serves_the_name() {
    local(async {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let mut running = start(&session, &system);
        running.mailbox.demand(reading());
        running.until_available().await;

        let client = connect(&session).await;
        inhibit(&client, PATH, "mpv", "video").await;
        until(&mut running.snapshot, |state| state.inhibitors.len() == 1).await;
        running.shutdown().await;
    })
    .await;
}

/// What the clients' text becomes: one line, no control characters, no more than 200.
#[tokio::test]
async fn logind_text_is_one_bounded_line_and_the_rows_are_capped() {
    local(async {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let logind = fake_logind(&system).await;
        logind
            .set_holders(&[("idle", "a\u{202E}b\nc", &"w".repeat(500), "block")])
            .await;
        let mut running = start(&session, &system);
        running.mailbox.demand(reading());
        let state = until(&mut running.snapshot, |state| !state.inhibitors.is_empty()).await;
        let [only] = state.inhibitors.as_slice() else {
            panic!("{:?}", state.inhibitors);
        };
        assert_eq!(only.application, "ab c");
        assert_eq!(only.reason.chars().count(), 200);

        let many: Vec<_> = (0..300)
            .map(|number| ("idle", format!("holder {number}"), "why", "block", USER))
            .collect();
        let borrowed: Vec<_> = many
            .iter()
            .map(|(what, who, why, mode, uid)| (*what, who.as_str(), *why, *mode, *uid))
            .collect();
        logind.set_holders_of(&borrowed).await;
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() > 1).await;
        assert_eq!(state.inhibitors.len(), 256);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn only_this_users_root_and_system_idle_locks_count() {
    local(async {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let logind = fake_logind(&system).await;
        // another account's lock: the list names a holder, none of them this user's
        logind
            .set_holders_of(&[("idle", "Firefox", "a call", "block", 4242)])
            .await;
        let mut running = start(&session, &system);
        running.mailbox.demand(reading());
        running.until_available().await;
        running.settled().await;
        assert_eq!(published(&running), nothing_held());

        // `BlockInhibited` is what announces a change, so the list changes through none
        logind.set_holders(&[]).await;
        running.settled().await;
        logind
            .set_holders_of(&[
                ("idle", "Firefox", "a call", "block", 4242),
                ("idle", "mine", "playing", "block", USER),
                ("idle", "backup", "running", "block", 0),
                ("idle", "mediad", "scanning", "block", 998),
                ("idle", "friend", "playing", "block", 1001),
            ])
            .await;
        let state = until(&mut running.snapshot, |state| state.inhibitors.len() == 3).await;
        assert_eq!(
            rows(&state),
            [
                ("mine", "playing"),
                ("backup", "running"),
                ("mediad", "scanning")
            ]
        );

        // only another account's lock again: nothing keeps this session from idling
        logind.set_holders(&[]).await;
        until(&mut running.snapshot, |state| state.inhibitors.is_empty()).await;
        logind
            .set_holders_of(&[("idle", "Firefox", "a call", "block", 4242)])
            .await;
        running.settled().await;
        assert_eq!(published(&running), nothing_held());
        running.shutdown().await;
    })
    .await;
}

/// Without a window that reads the inhibitors the service doesn't follow logind's idle blocks,
/// and follows them again, with their rows, when one does.
#[tokio::test]
async fn logind_is_followed_only_while_a_window_reads_the_inhibitors() {
    local(async {
        let (session, system) = (PrivateBus::start(), PrivateBus::start());
        let logind = fake_logind(&system).await;
        let mut running = start(&session, &system);
        running.until_available().await;
        logind
            .set_holders(&[("idle", "Chromium", "playing a video", "block")])
            .await;
        running.settled().await;
        assert_eq!(published(&running), nothing_held());

        running.mailbox.demand(reading());
        let state = until(&mut running.snapshot, |state| !state.inhibitors.is_empty()).await;
        assert_eq!(rows(&state), [("Chromium", "playing a video")]);

        // the read that follows the last one's end drops them
        running.mailbox.demand(serving());
        until(&mut running.snapshot, |state| state.inhibitors.is_empty()).await;
        logind.set_holders(&[]).await;
        logind
            .set_holders(&[("idle", "Firefox", "a call", "block")])
            .await;
        running.settled().await;
        assert_eq!(published(&running), nothing_held());
        running.shutdown().await;
    })
    .await;
}

/// A socket in front of the bus that the service connects through and the test can cut, which
/// ends the service's run (its connections close) while the clients stay on the bus.
struct Cuttable {
    address: String,
    streams: Arc<Mutex<Vec<UnixStream>>>,
}

impl Cuttable {
    fn in_front_of(bus: &PrivateBus) -> Self {
        let bus_path = bus.address.trim_start_matches("unix:path=").to_owned();
        let path = format!("{bus_path}.cuttable");
        let listener = UnixListener::bind(&path).unwrap();
        let streams = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&streams);
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(bus) = UnixStream::connect(&bus_path) else {
                    continue;
                };
                for (from, to) in [(&client, &bus), (&bus, &client)] {
                    let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
                    thread::spawn(move || io::copy(&mut from, &mut to).map(drop));
                }
                kept.lock().unwrap().extend([client, bus]);
            }
        });
        Self {
            address: format!("unix:path={path}"),
            streams,
        }
    }

    fn cut(&self) {
        for stream in self.streams.lock().unwrap().drain(..) {
            stream
                .shutdown(std::net::Shutdown::Both)
                .unwrap_or_default();
        }
    }
}

/// A run that ends and is restarted by the supervisor keeps what clients hold: their cookies
/// stay good, and a holder that left meanwhile is let go.
#[tokio::test]
async fn inhibitors_survive_a_restart_of_the_run() {
    local(async {
        let (session, system) = (PrivateBus::start(), no_logind());
        let front = Cuttable::in_front_of(&session);
        let mut running = Running::start(InhibitConfig::new(backends(&front.address, &system)));
        running.mailbox.demand(serving());
        running.until_available().await;

        let client = connect(&session).await;
        let leaver = connect(&session).await;
        let cookie = inhibit(&client, PATH, "mpv", "video").await;
        inhibit(&leaver, PATH, "gone", "soon").await;
        until(&mut running.snapshot, |state| state.inhibitors.len() == 2).await;

        front.cut();
        running.until_unavailable().await;
        leaver.close().await.unwrap();
        running.until_available().await;

        let state = until(&mut running.snapshot, |state| {
            rows(state) == [("mpv", "video")]
        })
        .await;
        assert_eq!(state.inhibitors, [screen_saver("mpv", "video")]);
        un_inhibit(&client, cookie).await.unwrap();
        until(&mut running.snapshot, |state| state.inhibitors.is_empty()).await;
        running.shutdown().await;
    })
    .await;
}
