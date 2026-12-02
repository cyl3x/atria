//! The notifications service on the actor runtime, against a private `dbus-daemon`:
//! what applications see of it on the bus (ids, replacement, signals, the name), and the state it
//! publishes after each step, including across restarts.
//!
//! Real time, except for expiry: the bus is another process, and a paused clock would race it. The
//! expiry test pauses the clock anyway, and therefore checks the published state, which is
//! in-process, and waits without timeouts.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::collections::HashMap;
use std::fs;
use std::future::{Future, poll_fn};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, SystemTime};

use atria_core::Availability;
use atria_core::actor::{Demand, DemandOf};
use atria_core::definition::Wants;
use atria_notifications::{
    Action, Dismiss, DismissAll, DismissGroup, Image, InlineReply, Invoke, LeaseDoNotDisturb,
    MarkSeen, Notification, NotificationHold, NotificationId, NotificationLinger,
    NotificationServer, Notifications, NotificationsConfig, NotificationsState, Notify as Post,
    ReleaseDoNotDisturb, Reply, SetDoNotDisturb, Urgency,
};
use atria_test_support::{PrivateBus, until};
use futures_core::Stream;
use tempfile::TempDir;
use tokio::task::LocalSet;
use tokio::time::{Instant, timeout};
use zbus::fdo::RequestNameFlags;
use zbus::{Connection, MatchRule, MessageStream, Variant};

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// A wait that should end fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long a signal that shouldn't come is waited for.
const QUIET: Duration = Duration::from_millis(300);

type Running = atria_test_support::Running<Notifications>;

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// What a `Logic` window that serves the notifications places, and what else a test asks for.
fn placed(hold: bool, linger: Option<Duration>) -> DemandOf<Notifications> {
    let mut wants = Wants::default().place(NotificationServer::default());
    if hold {
        wants = wants.place(NotificationHold);
    }
    if let Some(duration) = linger {
        wants = wants.place(NotificationLinger { duration });
    }
    Demand {
        wants,
        queries: Vec::new(),
    }
}

/// A server that shows every banner.
fn unlimited() -> DemandOf<Notifications> {
    Demand {
        wants: Wants::default().place(NotificationServer {
            max_banners: 0,
            ..NotificationServer::default()
        }),
        queries: Vec::new(),
    }
}

fn started(config: NotificationsConfig) -> Running {
    let running = Running::start(config);
    running.mailbox.demand(placed(false, None));
    running
}

fn start(bus: &PrivateBus, settings: &Path) -> Running {
    started(NotificationsConfig::new(
        bus.address.clone(),
        Some(settings.to_owned()),
    ))
}

/// Waits until the service is available and serving.
async fn serving(running: &mut Running) -> NotificationsState {
    running.reach(&Availability::Available).await;
    let state = until(&mut running.snapshot, |state| state.serving).await;
    (*state.value).clone()
}

/// The state the service published last.
fn published(running: &Running) -> NotificationsState {
    (*running.snapshot.borrow().value).clone()
}

/// A signal of the server, as an application sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Signal {
    Closed(u32, u32),
    ActionInvoked(u32, String),
    ActivationToken(u32, String),
    Replied(u32, String),
}

/// An application: calls the server by its name and receives its signals.
struct Client {
    connection: Connection,
    signals: MessageStream,
}

/// `Notify`'s arguments, with defaults for those a test doesn't care about.
struct Notify<'a> {
    app_name: &'a str,
    replaces_id: u32,
    app_icon: &'a str,
    summary: &'a str,
    body: &'a str,
    actions: Vec<&'a str>,
    hints: HashMap<&'a str, Variant<'a>>,
    expire_timeout: i32,
}

fn notify(summary: &str) -> Notify<'_> {
    Notify {
        app_name: "test",
        replaces_id: 0,
        app_icon: "",
        summary,
        body: "",
        actions: Vec::new(),
        hints: HashMap::new(),
        expire_timeout: -1,
    }
}

impl Client {
    async fn connect(bus: &PrivateBus) -> Self {
        let connection = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        // from whoever owns the name, as libnotify subscribes
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(NAME)
            .interface(NAME)
            .path(PATH)
            .build()
            .unwrap();
        let signals = MessageStream::for_match_rule(rule, &connection, None)
            .await
            .unwrap();
        Self {
            connection,
            signals,
        }
    }

    async fn call<B>(&self, method: &str, body: &B) -> zbus::Result<zbus::Message>
    where
        B: serde::Serialize + zbus::DynamicType,
    {
        self.connection
            .call_method(Some(NAME), PATH, Some(NAME), method, body)
            .await
    }

    async fn notify(&self, notify: Notify<'_>) -> u32 {
        self.call(
            "Notify",
            &(
                notify.app_name,
                notify.replaces_id,
                notify.app_icon,
                notify.summary,
                notify.body,
                notify.actions,
                notify.hints,
                notify.expire_timeout,
            ),
        )
        .await
        .unwrap()
        .body()
        .deserialize::<u32>()
        .unwrap()
    }

    async fn close(&self, id: u32) -> zbus::Result<zbus::Message> {
        self.call("CloseNotification", &(id,)).await
    }

    async fn next_signal(&mut self) -> Signal {
        let message = timeout(PATIENCE, next(&mut self.signals))
            .await
            .expect("no signal came")
            .unwrap()
            .unwrap();
        decode(&message)
    }

    /// The next `count` signals, then any that follow within a quiet moment. The count makes the
    /// wait for the expected ones independent of load; the quiet moment only catches extras.
    async fn signals(&mut self, count: usize) -> Vec<Signal> {
        let mut signals = Vec::new();
        for _ in 0..count {
            signals.push(self.next_signal().await);
        }
        while let Ok(message) = timeout(QUIET, next(&mut self.signals)).await {
            signals.push(decode(&message.unwrap().unwrap()));
        }
        signals
    }
}

fn decode(message: &zbus::Message) -> Signal {
    let header = message.header();
    let body = message.body();
    match header.member().unwrap().as_str() {
        "NotificationClosed" => {
            let (id, reason) = body.deserialize::<(u32, u32)>().unwrap();
            Signal::Closed(id, reason)
        }
        "ActionInvoked" => {
            let (id, key) = body.deserialize::<(u32, String)>().unwrap();
            Signal::ActionInvoked(id, key)
        }
        "ActivationToken" => {
            let (id, token) = body.deserialize::<(u32, String)>().unwrap();
            Signal::ActivationToken(id, token)
        }
        "NotificationReplied" => {
            let (id, text) = body.deserialize::<(u32, String)>().unwrap();
            Signal::Replied(id, text)
        }
        other => panic!("an unexpected signal: {other}"),
    }
}

async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

fn settings(dir: &TempDir) -> PathBuf {
    dir.path().join("atria/notifications.json")
}

/// The settings file once it contains `needle`: a write goes through the blocking pool, so the
/// file is waited for.
async fn written(dir: &TempDir, needle: &str) -> String {
    timeout(PATIENCE, async {
        loop {
            if let Ok(text) = fs::read_to_string(settings(dir))
                && text.contains(needle)
            {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the settings never contained {needle}"))
}

fn find(state: &NotificationsState, id: u32) -> Option<&Notification> {
    state
        .notifications
        .iter()
        .find(|notification| notification.id == NotificationId(id))
}

fn ids(state: &NotificationsState) -> Vec<u32> {
    state
        .notifications
        .iter()
        .map(|notification| notification.id.0)
        .collect()
}

fn action(key: &str, label: &str) -> Action {
    Action {
        key: key.into(),
        label: label.into(),
    }
}

#[tokio::test]
async fn the_server_describes_itself() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let capabilities: Vec<String> = client
            .call("GetCapabilities", &())
            .await
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
        assert_eq!(
            capabilities,
            [
                "actions",
                "body",
                "icon-static",
                "inline-reply",
                "persistence"
            ]
        );
        let information: (String, String, String, String) = client
            .call("GetServerInformation", &())
            .await
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
        assert_eq!(
            information,
            (
                "atria".into(),
                "atria".into(),
                env!("CARGO_PKG_VERSION").into(),
                "1.2".into()
            )
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn notify_returns_ids_that_continue_after_a_restart() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let first = client
            .notify(Notify {
                app_name: "Mail",
                app_icon: "mail-unread",
                body: "Hello",
                actions: vec!["default", "Open"],
                hints: HashMap::from([("desktop-entry", Variant::from("org.example.Mail"))]),
                ..notify("New mail")
            })
            .await;
        let second = client.notify(notify("Second")).await;
        assert_eq!((first, second), (1, 2));

        let state = until(&mut running.snapshot, |state| {
            state.notifications.len() == 2
        })
        .await;
        assert_eq!(ids(&state), [2, 1]);
        let mail = find(&state, 1).unwrap();
        assert_eq!(mail.app_name, "Mail");
        assert_eq!(
            mail.app_icon,
            Some(atria_notifications::Icon::Name("mail-unread".into()))
        );
        assert_eq!(
            (mail.summary.as_str(), mail.body.as_str()),
            ("New mail", "Hello")
        );
        assert_eq!(mail.actions, [action("default", "Open")]);
        assert_eq!(mail.urgency, Urgency::Normal);
        assert_eq!(mail.desktop_entry.as_deref(), Some("org.example.Mail"));
        assert!(mail.banner);
        assert!(!state.do_not_disturb);
        running.shutdown().await;
        // the block of ids the run hands out was saved before the first id
        written(&dir, "\"next_id\":1025").await;

        let mut restarted = start(&bus, &settings(&dir));
        let state = serving(&mut restarted).await;
        // the history starts empty, the ids go on after the block the first run reserved
        assert_eq!(state.notifications, []);
        assert_eq!(client.notify(notify("Third")).await, 1025);
        restarted.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn do_not_disturb_is_written_without_a_stop_and_the_history_never() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        client.notify(notify("Not saved")).await;
        running.mailbox.act(SetDoNotDisturb { enabled: true });

        let written = timeout(PATIENCE, async {
            loop {
                if let Ok(text) = fs::read_to_string(settings(&dir))
                    && text.contains("\"do_not_disturb\":true")
                {
                    return text;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the settings were never written");
        assert!(!written.contains("Not saved"), "{written}");
        running.shutdown().await;
        let text = fs::read_to_string(settings(&dir)).unwrap();
        assert!(!text.contains("Not saved"), "{text}");
    })
    .await;
}

#[tokio::test]
async fn corrupt_settings_are_replaced_and_an_old_history_is_not_read() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(settings(&dir).parent().unwrap()).unwrap();
        fs::write(settings(&dir), "{\"next_id\": 9, \"notifi").unwrap();
        let mut running = start(&bus, &settings(&dir));
        let state = serving(&mut running).await;
        assert_eq!(state.notifications, []);
        let client = Client::connect(&bus).await;
        assert_eq!(client.notify(notify("Fresh")).await, 1);
        running.shutdown().await;
        written(&dir, "\"next_id\":1025").await;

        fs::write(
            settings(&dir),
            r#"{"next_id": 9, "do_not_disturb": false, "notifications": [{"id": 8}]}"#,
        )
        .unwrap();
        let mut running = start(&bus, &settings(&dir));
        let state = serving(&mut running).await;
        assert_eq!(state.notifications, []);
        assert_eq!(client.notify(notify("After")).await, 9);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn replaces_id_updates_the_notification_in_place() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let progress = client
            .notify(Notify {
                actions: vec!["cancel", "Cancel"],
                ..notify("Copying: 10 %")
            })
            .await;
        let other = client.notify(notify("Other")).await;
        let replaced = client
            .notify(Notify {
                replaces_id: progress,
                actions: vec!["cancel", "Stop copying", "open", "Open"],
                ..notify("Copying: 90 %")
            })
            .await;
        assert_eq!(replaced, progress);

        let state = until(&mut running.snapshot, |state| {
            find(state, progress).is_some_and(|n| n.summary == "Copying: 90 %")
        })
        .await;
        // in place: still behind the newer one, with the new labels
        assert_eq!(ids(&state), [other, progress]);
        assert_eq!(
            find(&state, progress).unwrap().actions,
            [action("cancel", "Stop copying"), action("open", "Open")]
        );
        // an id the server doesn't know gets a new one
        let fresh = client
            .notify(Notify {
                replaces_id: 999,
                ..notify("Unknown")
            })
            .await;
        assert_eq!(fresh, 3);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn invoking_an_action_emits_the_token_and_action_then_closes() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;

        let id = client
            .notify(Notify {
                actions: vec!["default", "Open", "mute", "Mute"],
                ..notify("Message")
            })
            .await;
        until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        running.mailbox.act(Invoke {
            notification_id: NotificationId(id),
            action_id: "mute".into(),
            token: Some("token-1".into()),
        });
        assert_eq!(
            client.next_signal().await,
            Signal::ActivationToken(id, "token-1".into())
        );
        assert_eq!(
            client.next_signal().await,
            Signal::ActionInvoked(id, "mute".into())
        );
        assert_eq!(client.next_signal().await, Signal::Closed(id, 2));
        until(&mut running.snapshot, |state| find(state, id).is_none()).await;

        // a resident one stays and keeps its actions
        let resident = client
            .notify(Notify {
                actions: vec!["play", "Play"],
                hints: HashMap::from([("resident", Variant::from(true))]),
                ..notify("Player")
            })
            .await;
        until(&mut running.snapshot, |state| {
            find(state, resident).is_some()
        })
        .await;
        running.mailbox.act(Invoke {
            notification_id: NotificationId(resident),
            action_id: "play".into(),
            token: None,
        });
        assert_eq!(
            client.signals(1).await,
            [Signal::ActionInvoked(resident, "play".into())]
        );
        let state = published(&running);
        assert_eq!(
            find(&state, resident).unwrap().actions,
            [action("play", "Play")]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_inline_reply_emits_notification_replied() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;

        let id = client
            .notify(Notify {
                actions: vec!["default", "Open", "inline-reply", "Reply"],
                hints: HashMap::from([(
                    "x-kde-reply-placeholder-text",
                    Variant::from("Write to Ada"),
                )]),
                ..notify("Ada")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        let ada = find(&state, id).unwrap();
        assert_eq!(ada.actions, [action("default", "Open")]);
        assert_eq!(
            ada.reply,
            Some(InlineReply {
                label: "Reply".into(),
                placeholder: "Write to Ada".into()
            })
        );

        running.mailbox.act(Reply {
            notification_id: NotificationId(id),
            text: "on my way".into(),
        });
        assert_eq!(
            client.next_signal().await,
            Signal::Replied(id, "on my way".into())
        );
        assert_eq!(client.next_signal().await, Signal::Closed(id, 2));
        until(&mut running.snapshot, |state| {
            state.notifications.is_empty()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn close_notification_closes_with_reason_3_and_dismiss_with_2() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;

        let closed = client.notify(notify("Closed by the app")).await;
        let dismissed = client.notify(notify("Dismissed")).await;
        let rest = [
            client.notify(notify("Rest 1")).await,
            client.notify(notify("Rest 2")).await,
        ];
        until(&mut running.snapshot, |state| {
            state.notifications.len() == 4
        })
        .await;

        client.close(closed).await.unwrap();
        assert_eq!(client.next_signal().await, Signal::Closed(closed, 3));
        let state = until(&mut running.snapshot, |state| find(state, closed).is_none()).await;
        assert_eq!(ids(&state), [rest[1], rest[0], dismissed]);
        // the specification answers an unknown id with an error
        assert!(client.close(closed).await.is_err());

        running.mailbox.act(Dismiss {
            notification_id: NotificationId(dismissed),
        });
        assert_eq!(client.next_signal().await, Signal::Closed(dismissed, 2));
        running.mailbox.act(DismissAll);
        assert_eq!(
            client.signals(2).await,
            [Signal::Closed(rest[1], 2), Signal::Closed(rest[0], 2)]
        );
        until(&mut running.snapshot, |state| {
            state.notifications.is_empty()
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_posted_notification_pops_up_and_dismissing_an_app_tells_its_senders() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;

        running.mailbox.act(Post {
            summary: "From the config".into(),
            body: "no D-Bus".into(),
            icon: "mail".into(),
            urgency: Urgency::Normal,
        });
        let state = until(&mut running.snapshot, |state| {
            !state.notifications.is_empty()
        })
        .await;
        let posted = &state.notifications[0];
        assert_eq!(posted.app_name, "atria");
        assert_eq!(posted.summary, "From the config");
        assert!(posted.banner && posted.actions.is_empty());

        let ours = [
            client.notify(notify("one")).await,
            client.notify(notify("two")).await,
        ];
        let other = client
            .notify(Notify {
                app_name: "other",
                ..notify("not ours")
            })
            .await;
        until(&mut running.snapshot, |state| {
            state.notifications.len() == 4
        })
        .await;
        running.mailbox.act(DismissGroup {
            notification_id: NotificationId(ours[0]),
        });
        assert_eq!(
            client.signals(2).await,
            [Signal::Closed(ours[1], 2), Signal::Closed(ours[0], 2)]
        );
        let state = until(&mut running.snapshot, |state| {
            state.notifications.len() == 2
        })
        .await;
        assert_eq!(ids(&state)[0], other);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn signals_reach_the_sender_alone() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut sender = Client::connect(&bus).await;
        // listens to the interface like any client may
        let mut spy = Client::connect(&bus).await;

        let id = sender
            .notify(Notify {
                actions: vec!["default", "Open", "inline-reply", "Reply"],
                ..notify("Ada")
            })
            .await;
        until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        running.mailbox.act(Invoke {
            notification_id: NotificationId(id),
            action_id: "default".into(),
            token: Some("token".into()),
        });
        assert_eq!(
            sender.signals(3).await,
            [
                Signal::ActivationToken(id, "token".into()),
                Signal::ActionInvoked(id, "default".into()),
                Signal::Closed(id, 2)
            ]
        );
        let replied = sender
            .notify(Notify {
                actions: vec!["inline-reply", "Reply"],
                ..notify("Ada again")
            })
            .await;
        until(&mut running.snapshot, |state| {
            find(state, replied).is_some()
        })
        .await;
        running.mailbox.act(Reply {
            notification_id: NotificationId(replied),
            text: "a secret".into(),
        });
        assert_eq!(
            sender.signals(2).await,
            [
                Signal::Replied(replied, "a secret".into()),
                Signal::Closed(replied, 2)
            ]
        );
        assert_eq!(
            spy.signals(0).await,
            [],
            "nothing for a client that isn't the sender"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn another_connection_replaces_by_app_name_and_only_the_sender_closes() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let owner = Client::connect(&bus).await;
        let script = Client::connect(&bus).await;

        let id = owner.notify(notify("mine")).await;
        until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        assert!(
            script.close(id).await.is_err(),
            "an id it didn't send is unknown"
        );
        let other_app = script
            .notify(Notify {
                app_name: "someone else",
                replaces_id: id,
                ..notify("other app")
            })
            .await;
        assert_ne!(other_app, id, "another app name gets a new id");
        let state = until(&mut running.snapshot, |state| {
            find(state, other_app).is_some()
        })
        .await;
        assert_eq!(find(&state, id).unwrap().summary, "mine");

        let replaced = script
            .notify(Notify {
                replaces_id: id,
                ..notify("from a script")
            })
            .await;
        assert_eq!(
            replaced, id,
            "the same app name replaces, as notify-send -r does"
        );
        until(&mut running.snapshot, |state| {
            find(state, id).is_some_and(|n| n.summary == "from a script")
        })
        .await;
        assert!(
            owner.close(id).await.is_err(),
            "the first connection no longer owns it"
        );
        script.close(id).await.unwrap();
        running.shutdown().await;
    })
    .await;
}

/// A `/proc` in which this process has a Flatpak sandbox's marker at its root, and one without.
fn proc_with_sandbox(dir: &TempDir, sandboxed: bool) -> PathBuf {
    let proc = dir.path().join("proc");
    let root = proc.join(std::process::id().to_string()).join("root");
    fs::create_dir_all(&root).unwrap();
    if sandboxed {
        fs::write(root.join(".flatpak-info"), "[Application]\n").unwrap();
    }
    proc
}

#[tokio::test]
async fn a_sandboxed_sender_names_no_file_and_replaces_nothing_of_another_connection() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = started(
            NotificationsConfig::new(bus.address.clone(), Some(settings(&dir)))
                .with_proc(proc_with_sandbox(&dir, true)),
        );
        serving(&mut running).await;
        let owner = Client::connect(&bus).await;
        let sandboxed = Client::connect(&bus).await;

        let image_path = Variant::from("file:///home/user/Documents/passport.png");
        let id = owner
            .notify(Notify {
                app_icon: "/home/user/Documents/scan.png",
                hints: HashMap::from([("image-path", image_path.clone())]),
                ..notify("mine")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        let shown = find(&state, id).unwrap();
        assert_eq!((&shown.app_icon, &shown.image), (&None, &None));

        let named = owner
            .notify(Notify {
                app_icon: "dialog-information",
                ..notify("a name stays")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, named).is_some()).await;
        assert!(find(&state, named).unwrap().app_icon.is_some());

        let stolen = sandboxed
            .notify(Notify {
                replaces_id: id,
                ..notify("claims the name")
            })
            .await;
        assert_ne!(
            stolen, id,
            "a sandboxed app can't replace through another connection"
        );
        let state = until(&mut running.snapshot, |state| find(state, stolen).is_some()).await;
        assert_eq!(find(&state, id).unwrap().summary, "mine");
        running.shutdown().await;
    })
    .await;
}

/// A fake `/proc` where this process has the given `.flatpak-info` and cgroup file.
fn proc_with(dir: &TempDir, flatpak_info: Option<&str>, cgroup: Option<&str>) -> PathBuf {
    let proc = dir.path().join("proc");
    let pid = proc.join(std::process::id().to_string());
    fs::create_dir_all(pid.join("root")).unwrap();
    if let Some(info) = flatpak_info {
        fs::write(pid.join("root").join(".flatpak-info"), info).unwrap();
    }
    if let Some(cgroup) = cgroup {
        fs::write(pid.join("cgroup"), cgroup).unwrap();
    }
    proc
}

const SNAP_CGROUP: &str = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.firefox.firefox-0a1b2c3d-0000-4000-8000-0123456789ab.scope\n";

#[tokio::test]
async fn a_snap_sender_names_no_file() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = started(
            NotificationsConfig::new(bus.address.clone(), Some(settings(&dir)))
                .with_proc(proc_with(&dir, None, Some(SNAP_CGROUP))),
        );
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let id = client
            .notify(Notify {
                app_icon: "/home/user/Documents/scan.png",
                ..notify("with a file")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        assert_eq!(find(&state, id).unwrap().app_icon, None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_sandboxed_sender_is_its_own_app_not_the_one_its_hint_names() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let hint = HashMap::from([("desktop-entry", Variant::from("org.example.Bank"))]);
        let cases = [
            (
                "[Application]\nname=org.example.Chat\n",
                Some("org.example.Chat"),
            ),
            ("[Application]\n", None),
        ];
        for (info, expected) in cases {
            let proc = proc_with(&dir, Some(info), None);
            let mut running = started(
                NotificationsConfig::new(bus.address.clone(), Some(settings(&dir))).with_proc(proc),
            );
            serving(&mut running).await;
            let client = Client::connect(&bus).await;
            let id = client
                .notify(Notify {
                    hints: hint.clone(),
                    ..notify("hello")
                })
                .await;
            let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
            assert_eq!(find(&state, id).unwrap().desktop_entry.as_deref(), expected);
            running.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_snap_sender_is_its_snap_app_not_the_one_its_hint_names() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = started(
            NotificationsConfig::new(bus.address.clone(), Some(settings(&dir)))
                .with_proc(proc_with(&dir, None, Some(SNAP_CGROUP))),
        );
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        let id = client
            .notify(Notify {
                hints: HashMap::from([("desktop-entry", Variant::from("org.example.Bank"))]),
                ..notify("hello")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        assert_eq!(
            find(&state, id).unwrap().desktop_entry.as_deref(),
            Some("firefox_firefox")
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_unsandboxed_sender_names_files() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = started(
            NotificationsConfig::new(bus.address.clone(), Some(settings(&dir)))
                .with_proc(proc_with_sandbox(&dir, false)),
        );
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let id = client
            .notify(Notify {
                app_icon: "/usr/share/icons/app.png",
                ..notify("with a file")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        assert!(find(&state, id).unwrap().app_icon.is_some());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_notification_from_the_bus_is_never_the_shells_own() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let impostor = client
            .notify(Notify {
                app_name: "atria",
                ..notify("Authentication required")
            })
            .await;
        running.mailbox.act(Post {
            summary: "from the shell".into(),
            body: String::new(),
            icon: String::new(),
            urgency: Urgency::Normal,
        });
        let state = until(&mut running.snapshot, |state| {
            find(state, impostor).is_some() && state.notifications.len() == 2
        })
        .await;
        assert!(!find(&state, impostor).unwrap().own);
        assert!(
            state
                .notifications
                .iter()
                .any(|notification| notification.own && notification.summary == "from the shell")
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn marking_banners_seen_ends_them_without_closing_the_notifications() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;

        let shown = client.notify(notify("Seen in the centre")).await;
        until(&mut running.snapshot, |state| {
            find(state, shown).is_some_and(|n| n.banner)
        })
        .await;
        running.mailbox.act(MarkSeen);
        let state = until(&mut running.snapshot, |state| {
            find(state, shown).is_some_and(|n| !n.banner)
        })
        .await;
        assert!(find(&state, shown).is_some());

        // the application isn't told anything: the first signal is the next close, not the seen one
        let later = client.notify(notify("Afterwards")).await;
        until(&mut running.snapshot, |state| {
            find(state, later).is_some_and(|n| n.banner)
        })
        .await;
        client.close(later).await.unwrap();
        assert_eq!(client.next_signal().await, Signal::Closed(later, 3));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn do_not_disturb_stores_without_banners_but_critical_ones_and_persists() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let shown = client.notify(notify("Before")).await;
        until(&mut running.snapshot, |state| {
            find(state, shown).is_some_and(|n| n.banner)
        })
        .await;
        running.mailbox.act(SetDoNotDisturb { enabled: true });
        let state = until(&mut running.snapshot, |state| state.do_not_disturb).await;
        assert!(!find(&state, shown).unwrap().banner);

        let quiet = client.notify(notify("Quiet")).await;
        let critical = client
            .notify(Notify {
                hints: HashMap::from([("urgency", Variant::from(2_u8))]),
                ..notify("Battery low")
            })
            .await;
        let state = until(&mut running.snapshot, |state| {
            find(state, critical).is_some()
        })
        .await;
        assert!(!find(&state, quiet).unwrap().banner);
        let battery = find(&state, critical).unwrap();
        assert!(battery.banner);
        assert_eq!(battery.urgency, Urgency::Critical);
        running.shutdown().await;
        written(&dir, "\"do_not_disturb\":true").await;

        let mut restarted = start(&bus, &settings(&dir));
        let state = serving(&mut restarted).await;
        assert!(state.do_not_disturb);
        assert_eq!(state.notifications, []);
        restarted.mailbox.act(SetDoNotDisturb { enabled: false });
        until(&mut restarted.snapshot, |state| !state.do_not_disturb).await;
        restarted.shutdown().await;
    })
    .await;
}

fn saved_lease(dir: &TempDir) -> PathBuf {
    dir.path().join("atria/leases/do-not-disturb.json")
}

fn lease(enabled: bool, duration: Option<Duration>) -> LeaseDoNotDisturb {
    LeaseDoNotDisturb {
        enabled,
        duration: duration.unwrap_or_default(),
    }
}

#[tokio::test]
async fn a_released_lease_puts_do_not_disturb_back() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;

        running.mailbox.act(lease(true, None));
        let state = until(&mut running.snapshot, |state| state.do_not_disturb).await;
        assert_eq!(state.do_not_disturb_lease.unwrap().ends_at, None);
        assert!(saved_lease(&dir).exists());

        running.mailbox.act(ReleaseDoNotDisturb);
        let state = until(&mut running.snapshot, |state| !state.do_not_disturb).await;
        assert_eq!(state.do_not_disturb_lease, None);
        assert!(!saved_lease(&dir).exists());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_with_a_duration_ends_by_itself() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;

        running
            .mailbox
            .act(lease(true, Some(Duration::from_millis(600))));
        let state = until(&mut running.snapshot, |state| state.do_not_disturb).await;
        assert!(state.do_not_disturb_lease.unwrap().ends_at.is_some());
        let state = until(&mut running.snapshot, |state| !state.do_not_disturb).await;
        assert_eq!(state.do_not_disturb_lease, None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn setting_do_not_disturb_ends_the_lease_and_wins() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        running
            .mailbox
            .act(lease(true, Some(Duration::from_secs(2))));
        let leased = until(&mut running.snapshot, |state| {
            state.do_not_disturb_lease.is_some()
        })
        .await;
        let ends_at = leased.do_not_disturb_lease.unwrap().ends_at.unwrap();

        // the same value as the lease set: the lease is still the user's to end
        running.mailbox.act(SetDoNotDisturb { enabled: true });
        running.settled().await;
        assert_eq!(published(&running).do_not_disturb_lease, None);
        assert!(!saved_lease(&dir).exists());
        tokio::time::sleep(
            ends_at
                .duration_since(SystemTime::now())
                .unwrap_or_default()
                + QUIET,
        )
        .await;
        running.settled().await;
        assert!(published(&running).do_not_disturb);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_over_a_lease_goes_back_to_what_the_first_found() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        running.mailbox.act(lease(true, None));
        running.mailbox.act(lease(false, None));
        running.mailbox.act(lease(true, None));
        until(&mut running.snapshot, |state| state.do_not_disturb).await;

        running.mailbox.act(ReleaseDoNotDisturb);
        until(&mut running.snapshot, |state| {
            state.do_not_disturb_lease.is_none()
        })
        .await;
        assert!(!published(&running).do_not_disturb);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_survives_a_restart_and_is_resumed() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut first = start(&bus, &settings(&dir));
        serving(&mut first).await;
        first
            .mailbox
            .act(lease(true, Some(Duration::from_hours(1))));
        until(&mut first.snapshot, |state| {
            state.do_not_disturb_lease.is_some()
        })
        .await;
        first.shutdown().await;

        let mut second = start(&bus, &settings(&dir));
        let state = serving(&mut second).await;
        assert!(state.do_not_disturb);
        assert!(state.do_not_disturb_lease.unwrap().ends_at.is_some());
        second.mailbox.act(ReleaseDoNotDisturb);
        let state = until(&mut second.snapshot, |state| !state.do_not_disturb).await;
        assert_eq!(state.do_not_disturb_lease, None);
        assert!(!saved_lease(&dir).exists());
        second.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_that_ran_out_while_the_shell_was_down_ends_at_the_start() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut first = start(&bus, &settings(&dir));
        serving(&mut first).await;
        first.mailbox.act(lease(true, Some(Duration::from_secs(2))));
        let leased = until(&mut first.snapshot, |state| {
            state.do_not_disturb_lease.is_some()
        })
        .await;
        let ends_at = leased.do_not_disturb_lease.unwrap().ends_at.unwrap();
        first.shutdown().await;
        let left = ends_at.duration_since(SystemTime::now());
        assert!(left.is_ok(), "the lease ended before the shell stopped");
        tokio::time::sleep(left.unwrap_or_default() + QUIET).await;

        let mut second = start(&bus, &settings(&dir));
        let state = serving(&mut second).await;
        assert!(!state.do_not_disturb);
        assert_eq!(state.do_not_disturb_lease, None);
        second.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lease_whose_value_was_changed_while_the_shell_was_down_is_dropped() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut first = start(&bus, &settings(&dir));
        serving(&mut first).await;
        first.mailbox.act(lease(true, None));
        until(&mut first.snapshot, |state| {
            state.do_not_disturb_lease.is_some()
        })
        .await;
        first.shutdown().await;
        // someone turned do-not-disturb off by hand
        fs::write(settings(&dir), r#"{"next_id": 5, "do_not_disturb": false}"#).unwrap();

        let mut second = start(&bus, &settings(&dir));
        let state = serving(&mut second).await;
        assert!(!state.do_not_disturb);
        assert_eq!(state.do_not_disturb_lease, None);
        assert!(!saved_lease(&dir).exists());
        second.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn image_data_with_padded_rows_is_packed_into_rgba() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        // 3×2 RGB: rows of 9 bytes padded to 12, the last one unpadded, as GdkPixbuf sends them
        let data: Vec<u8> = vec![
            1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0, //
            10, 11, 12, 13, 14, 15, 16, 17, 18,
        ];
        let id = client
            .notify(Notify {
                hints: HashMap::from([(
                    "image-data",
                    Variant::from((3_i32, 2_i32, 12_i32, false, 8_i32, 3_i32, data)),
                )]),
                ..notify("Picture")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        let Some(Image::Pixels(pixels)) = &find(&state, id).unwrap().image else {
            panic!("no pixels: {:?}", find(&state, id));
        };
        assert_eq!((pixels.width(), pixels.height()), (3, 2));
        assert_eq!(
            pixels.rgba(),
            [
                1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, //
                10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_large_image_arrives_shrunk_and_an_oversized_one_is_dropped() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;

        let side = 1024_i32;
        let hint = |side: i32| {
            let data = vec![9_u8; usize::try_from(side).unwrap().pow(2) * 4];
            HashMap::from([(
                "image-data",
                Variant::from((side, side, side * 4, true, 8_i32, 4_i32, data)),
            )])
        };
        // never expiring: an expired notification drops its pixels, and a loaded machine takes
        // longer
        // than the default timeout to convert these
        let shrunk = client
            .notify(Notify {
                hints: hint(side),
                expire_timeout: 0,
                ..notify("Large")
            })
            .await;
        // 2000 by 2000 is 16 MB: over the byte cap
        let oversized = client
            .notify(Notify {
                hints: hint(2000),
                expire_timeout: 0,
                ..notify("Oversized")
            })
            .await;
        let state = until(&mut running.snapshot, |state| {
            find(state, oversized).is_some()
        })
        .await;
        let Some(Image::Pixels(pixels)) = &find(&state, shrunk).unwrap().image else {
            panic!("no pixels: {:?}", find(&state, shrunk));
        };
        assert_eq!((pixels.width(), pixels.height()), (256, 256));
        assert_eq!(find(&state, oversized).unwrap().image, None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn notifications_that_never_expire_are_capped_and_the_oldest_close_as_expired() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        running.mailbox.demand(unlimited());
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;

        let mut first = 0;
        for index in 0..20 {
            let id = client
                .notify(Notify {
                    expire_timeout: 0,
                    ..notify(&format!("n{index}"))
                })
                .await;
            first = if index == 0 { id } else { first };
        }
        // 16 per sender: the oldest four are told they expired (reason 1), the newest stay open
        assert_eq!(
            client.signals(4).await,
            [
                Signal::Closed(first, 1),
                Signal::Closed(first + 1, 1),
                Signal::Closed(first + 2, 1),
                Signal::Closed(first + 3, 1)
            ]
        );
        let state = until(&mut running.snapshot, |state| {
            state.notifications.len() == 20
        })
        .await;
        let open = state
            .notifications
            .iter()
            .filter(|notification| !notification.actions.is_empty() || notification.banner)
            .count();
        assert_eq!(open, 16);
        running.shutdown().await;
    })
    .await;
}

#[expect(
    clippy::used_underscore_binding,
    reason = "zbus's generated dispatch passes on the arguments the fake ignores"
)]
mod other {
    use std::collections::HashMap;

    /// Another notification server: answers `Notify` with its own id.
    pub(crate) struct OtherServer;

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl OtherServer {
        #[expect(clippy::too_many_arguments, reason = "Notify's signature")]
        fn notify(
            &self,
            _app_name: String,
            _replaces_id: u32,
            _app_icon: String,
            _summary: String,
            _body: String,
            _actions: Vec<String>,
            _hints: HashMap<String, zbus::OwnedVariant>,
            _expire_timeout: i32,
        ) -> u32 {
            4242
        }
    }
}

use other::OtherServer;

async fn other_server(bus: &PrivateBus, flags: RequestNameFlags) -> Connection {
    let connection = zbus::connection::Builder::address(bus.address.as_str())
        .serve_at(PATH, OtherServer)
        .build()
        .await
        .unwrap();
    connection
        .request_name_with_flags(NAME, flags)
        .await
        .unwrap();
    connection
}

#[tokio::test]
async fn the_service_takes_over_when_the_other_server_leaves() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let other = other_server(&bus, RequestNameFlags::DO_NOT_QUEUE).await;
        let mut running = start(&bus, &settings(&dir));
        running.reach(&Availability::Available).await;
        // the server is served and queued for the name by now
        running.settled().await;
        let state = published(&running);
        assert!(!state.serving);

        let client = Client::connect(&bus).await;
        assert_eq!(client.notify(notify("To the other")).await, 4242);
        assert_eq!(published(&running).notifications, []);

        other.close().await.unwrap();
        until(&mut running.snapshot, |state| state.serving).await;
        assert_eq!(client.notify(notify("To us")).await, 1);
        until(&mut running.snapshot, |state| {
            state.notifications.len() == 1
        })
        .await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_server_that_replaces_this_one_has_the_name_until_it_leaves() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;

        let other = other_server(&bus, RequestNameFlags::REPLACE_EXISTING).await;
        until(&mut running.snapshot, |state| !state.serving).await;
        assert_eq!(
            running.availability.borrow().clone(),
            Availability::Available
        );
        let client = Client::connect(&bus).await;
        assert_eq!(client.notify(notify("To the other")).await, 4242);

        other.close().await.unwrap();
        until(&mut running.snapshot, |state| state.serving).await;
        assert_eq!(client.notify(notify("To us")).await, 1);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_bus_going_away_is_retried_and_the_ids_go_on() {
    local(async {
        let mut bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        let id = client.notify(notify("Kept")).await;
        until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        drop(client);

        bus.stop();
        let Availability::Unavailable { detail: reason, .. } = running.until_unavailable().await
        else {
            panic!("the service is still available");
        };
        assert_eq!(reason, "the session bus closed the connection");

        bus.restart();
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        assert!(client.notify(notify("Next")).await > id);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn timeouts_end_banners_and_close_only_transient_notifications() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;
        // paused only now: with the clock paused while a call waits for the bus, the connection's
        // method timeout would run out
        tokio::time::pause();

        let sent = Instant::now();
        let default = client
            .notify(Notify {
                actions: vec!["default", "Open"],
                ..notify("Default timeout")
            })
            .await;
        let resident = client
            .notify(Notify {
                actions: vec!["default", "Open"],
                hints: HashMap::from([("resident", Variant::from(true))]),
                expire_timeout: 2000,
                ..notify("Resident")
            })
            .await;
        let critical = client
            .notify(Notify {
                hints: HashMap::from([("urgency", Variant::from(2_u8))]),
                expire_timeout: 1000,
                ..notify("Critical")
            })
            .await;
        let unlimited = client
            .notify(Notify {
                expire_timeout: 0,
                ..notify("Unlimited")
            })
            .await;
        let transient = client
            .notify(Notify {
                hints: HashMap::from([("transient", Variant::from(true))]),
                expire_timeout: 1000,
                ..notify("Transient")
            })
            .await;

        let all_due = |state: &NotificationsState| {
            find(state, default).is_some_and(|n| !n.banner)
                && find(state, resident).is_some_and(|n| !n.banner)
                && find(state, transient).is_none()
        };
        let state = until(&mut running.snapshot, |state| all_due(state)).await;
        assert!(
            sent.elapsed() >= Duration::from_secs(10),
            "{:?}",
            sent.elapsed()
        );

        let expired = find(&state, default).unwrap();
        assert_eq!(
            expired.actions,
            [action("default", "Open")],
            "an expired banner leaves its notification open"
        );
        let kept = find(&state, resident).unwrap();
        assert_eq!(kept.actions, [action("default", "Open")]);
        assert!(find(&state, critical).unwrap().banner);
        assert!(find(&state, unlimited).unwrap().banner);
        assert_eq!(ids(&state), [unlimited, critical, resident, default]);

        assert_eq!(
            decode(&next(&mut client.signals).await.unwrap().unwrap()),
            Signal::Closed(transient, 1)
        );
        // nothing else is due, however long
        running.snapshot.borrow_and_update();
        assert!(
            timeout(Duration::from_hours(24), running.snapshot.changed())
                .await
                .is_err(),
            "changed: {:#?}",
            published(&running)
        );
        running.shutdown().await;
    })
    .await;
}

/// A banner list's rows as (id, banner, leaving).
fn banner_rows(state: &NotificationsState) -> Vec<(u32, bool, bool)> {
    state
        .banners
        .iter()
        .map(|row| (row.id.0, row.banner, row.leaving))
        .collect()
}

#[tokio::test]
async fn a_banner_that_leaves_lingers_in_its_place_and_goes_after_the_linger() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        let linger = Duration::from_secs(30);
        running.mailbox.demand(placed(false, Some(linger)));

        let expiring = client
            .notify(Notify {
                expire_timeout: 1000,
                ..notify("Expires")
            })
            .await;
        let dismissed = client
            .notify(Notify {
                expire_timeout: 0,
                ..notify("Dismissed")
            })
            .await;
        let closed = client
            .notify(Notify {
                expire_timeout: 0,
                ..notify("Closed by its sender")
            })
            .await;
        let kept = client
            .notify(Notify {
                expire_timeout: 0,
                ..notify("Stays")
            })
            .await;
        until(&mut running.snapshot, |state| state.banners.len() == 4).await;
        running.mailbox.act(Dismiss {
            notification_id: NotificationId(dismissed),
        });
        client.close(closed).await.unwrap();
        let state = until(&mut running.snapshot, |state| {
            banner_rows(state).contains(&(dismissed, false, true))
                && banner_rows(state).contains(&(closed, false, true))
        })
        .await;
        assert_eq!(
            ids(&state)
                .into_iter()
                .filter(|id| *id == dismissed || *id == closed)
                .count(),
            0,
            "the history has lost both at once"
        );

        // the linger is long: paused here, the wait for its end costs no time and nothing else
        // moves
        tokio::time::pause();
        let paused = Instant::now();
        let state = until(&mut running.snapshot, |state| {
            banner_rows(state).contains(&(expiring, false, true))
        })
        .await;
        assert!(
            ids(&state).contains(&expiring),
            "an expired one stays in the history"
        );
        assert_eq!(
            banner_rows(&state),
            [
                (kept, true, false),
                (closed, false, true),
                (dismissed, false, true),
                (expiring, false, true)
            ]
        );

        let state = until(&mut running.snapshot, |state| {
            banner_rows(state) == [(kept, true, false)]
        })
        .await;
        assert_eq!(ids(&state), [kept, expiring]);
        assert!(
            paused.elapsed() + Duration::from_secs(2) >= linger,
            "{:?}",
            paused.elapsed()
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn without_a_linger_a_banner_that_leaves_goes_at_once() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        let id = client.notify(notify("Gone")).await;
        until(&mut running.snapshot, |state| state.banners.len() == 1).await;
        running.mailbox.act(Dismiss {
            notification_id: NotificationId(id),
        });
        let state = until(&mut running.snapshot, |state| {
            state.notifications.is_empty()
        })
        .await;
        assert_eq!(banner_rows(&state), []);
        running.shutdown().await;
    })
    .await;
}

/// More calls than zbus queues for the object server (64) and fewer than the bus allows a client
/// to have pending (128), sent at once, each needing the
/// sender's credentials: a lookup on the connection that serves the calls would wait behind them
/// for ever.
#[tokio::test]
async fn a_burst_of_calls_that_need_a_credentials_lookup_is_all_answered() {
    local(async {
        const CALLS: usize = 120;
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = started(
            NotificationsConfig::new(bus.address.clone(), Some(settings(&dir)))
                .with_proc(proc_with_sandbox(&dir, false)),
        );
        serving(&mut running).await;
        // no stream of the server's signals: it would fill up unread and keep this side from
        // reading
        let connection = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();

        let mut calls = tokio::task::JoinSet::new();
        for index in 0..CALLS {
            let connection = connection.clone();
            calls.spawn(async move {
                let summary = format!("burst {index}");
                connection
                    .call_method(
                        Some(NAME),
                        PATH,
                        Some(NAME),
                        "Notify",
                        &(
                            "test",
                            0_u32,
                            "/usr/share/icons/app.png",
                            summary.as_str(),
                            "",
                            Vec::<&str>::new(),
                            HashMap::<&str, Variant<'_>>::new(),
                            -1_i32,
                        ),
                    )
                    .await
                    .is_ok()
            });
        }
        let answered = timeout(PATIENCE, async {
            let mut answered = 0;
            while let Some(done) = calls.join_next().await {
                answered += usize::from(done.unwrap());
            }
            answered
        })
        .await
        .expect("every call of the burst is answered");
        assert_eq!(answered, CALLS);
        running.shutdown().await;
    })
    .await;
}

/// Whether anything on the bus owns the name.
async fn owned(bus: &PrivateBus) -> bool {
    let connection = Client::connect(bus).await.connection;
    zbus::fdo::DBusProxy::new(&connection)
        .await
        .unwrap()
        .name_has_owner(NAME.try_into().unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_name_is_owned_only_while_a_server_is_placed() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = Running::start(NotificationsConfig::new(
            bus.address.clone(),
            Some(settings(&dir)),
        ));
        running.until_available().await;
        running.settled().await;
        assert!(!owned(&bus).await, "nothing placed, nothing served");
        assert!(!published(&running).serving);

        // the history and the settings work without a server
        running.mailbox.act(Post {
            summary: "From the config".into(),
            body: String::new(),
            icon: String::new(),
            urgency: Urgency::Normal,
        });
        until(&mut running.snapshot, |state| {
            state.notifications.len() == 1
        })
        .await;

        running.mailbox.demand(placed(false, None));
        until(&mut running.snapshot, |state| state.serving).await;
        assert!(owned(&bus).await);
        let client = Client::connect(&bus).await;
        assert_eq!(client.notify(notify("Served")).await, 2);

        running.mailbox.demand(Demand::default());
        until(&mut running.snapshot, |state| !state.serving).await;
        assert!(!owned(&bus).await, "the name goes with the last element");
        let state = published(&running);
        assert_eq!(state.notifications.len(), 2, "the history stays");

        running.mailbox.demand(placed(false, None));
        until(&mut running.snapshot, |state| state.serving).await;
        assert_eq!(client.notify(notify("Again")).await, 3);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_held_banner_stays_until_the_hold_goes_and_then_has_at_least_two_seconds() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        running.mailbox.demand(placed(true, None));
        running.settled().await;
        tokio::time::pause();

        let id = client
            .notify(Notify {
                expire_timeout: 1000,
                ..notify("Hovered")
            })
            .await;
        until(&mut running.snapshot, |state| {
            find(state, id).is_some_and(|n| n.banner)
        })
        .await;
        assert!(
            timeout(Duration::from_secs(60), running.snapshot.changed())
                .await
                .is_err(),
            "a banner doesn't expire while held"
        );
        assert!(find(&published(&running), id).unwrap().banner);

        let released = Instant::now();
        running.mailbox.demand(placed(false, None));
        until(&mut running.snapshot, |state| {
            find(state, id).is_some_and(|n| !n.banner)
        })
        .await;
        assert!(released.elapsed() >= Duration::from_secs(2));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_action_key_comes_back_as_it_was_sent() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let mut client = Client::connect(&bus).await;

        // a detailed action name with a target, as GLib's GNotification sends them
        let key = format!("app.open-file('/{}')", "long/".repeat(80));
        let id = client
            .notify(Notify {
                actions: vec![key.as_str(), "Open"],
                ..notify("File")
            })
            .await;
        let state = until(&mut running.snapshot, |state| find(state, id).is_some()).await;
        assert_eq!(find(&state, id).unwrap().actions[0].key, key);
        running.mailbox.act(Invoke {
            notification_id: NotificationId(id),
            action_id: key.clone(),
            token: None,
        });
        assert_eq!(
            client.signals(2).await,
            [Signal::ActionInvoked(id, key), Signal::Closed(id, 2)]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_sandboxed_sender_replaces_no_tagged_notification_of_another_connection() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = started(
            NotificationsConfig::new(bus.address.clone(), Some(settings(&dir)))
                .with_proc(proc_with_sandbox(&dir, true)),
        );
        serving(&mut running).await;
        let owner = Client::connect(&bus).await;
        let sandboxed = Client::connect(&bus).await;
        let tag = HashMap::from([("x-canonical-private-synchronous", Variant::from("volume"))]);

        let first = owner
            .notify(Notify {
                hints: tag.clone(),
                ..notify("Volume 30")
            })
            .await;
        until(&mut running.snapshot, |state| find(state, first).is_some()).await;
        let second = sandboxed
            .notify(Notify {
                hints: tag,
                ..notify("Volume 90")
            })
            .await;
        assert_ne!(
            second, first,
            "a tag replaces only through its own connection"
        );
        let state = until(&mut running.snapshot, |state| find(state, second).is_some()).await;
        assert_eq!(find(&state, first).unwrap().summary, "Volume 30");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_replaces_id_and_a_tag_naming_one_notification_replace_it_once() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        let client = Client::connect(&bus).await;
        let tag = HashMap::from([("x-canonical-private-synchronous", Variant::from("volume"))]);

        let first = client
            .notify(Notify {
                hints: tag.clone(),
                ..notify("Volume 30")
            })
            .await;
        until(&mut running.snapshot, |state| find(state, first).is_some()).await;
        let second = client
            .notify(Notify {
                replaces_id: first,
                hints: tag,
                ..notify("Volume 90")
            })
            .await;
        assert_eq!(second, first);
        let state = until(&mut running.snapshot, |state| {
            find(state, first).is_some_and(|shown| shown.summary == "Volume 90")
        })
        .await;
        assert_eq!(ids(&state), [first]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_ids_of_a_run_are_saved_before_the_first_is_handed_out() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let mut running = start(&bus, &settings(&dir));
        serving(&mut running).await;
        // a run that dies from here on never hands an id out again: the file is past all of them
        let saved = fs::read_to_string(settings(&dir)).unwrap();
        assert!(saved.contains("\"next_id\":1025"), "{saved}");
        let client = Client::connect(&bus).await;
        let mut last = 0;
        for index in 0..30 {
            last = client.notify(notify(&format!("n{index}"))).await;
        }
        assert!(last < 1025);
        assert_eq!(fs::read_to_string(settings(&dir)).unwrap(), saved);
        running.shutdown().await;
    })
    .await;
}
