//! The notifications service on the private session bus of a headless session (docs/testing.md,
//! "Headless session"), with libnotify's `notify-send` as the application. Ignored by default;
//! run it inside a session:
//!
//! ```text
//! headless -n NAME run cargo test -p atria-notifications --test headless -- --ignored --nocapture
//! ```
//!
//! It refuses to run anywhere else: the bus is the session's own socket, never one from the
//! environment, and `notify-send` is given that bus explicitly. It sends nothing until the service
//! owns the name, so the session bus never starts another notification server for it.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command as Process, Stdio};
use std::time::Duration;

use atria_core::actor::Demand;
use atria_core::spawn_blocking;
use atria_e2e::Session;
use atria_notifications::{
    Icon, Image, Invoke, NotificationId, NotificationServer, Notifications, NotificationsConfig,
    NotificationsState, Urgency,
};
use atria_test_support::{Running, until};
use tempfile::TempDir;
use tokio::task::LocalSet;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(10);

fn notify_send(bus: &str, args: &[&str]) -> Child {
    Process::new("notify-send")
        .args(args)
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .stdout(Stdio::piped())
        .spawn()
        .expect("notify-send (libnotify) on PATH")
}

/// Runs `notify-send` to its end and returns what it printed.
async fn run_notify_send(bus: &str, args: &[&str]) -> String {
    let child = notify_send(bus, args);
    let output = timeout(PATIENCE, spawn_blocking(move || child.wait_with_output()))
        .await
        .expect("notify-send didn't end")
        .unwrap()
        .unwrap();
    assert!(output.status.success(), "notify-send {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn has(state: &NotificationsState, id: u32) -> bool {
    state
        .notifications
        .iter()
        .any(|notification| notification.id == NotificationId(id))
}

/// An action, with its activation token, reaches `notify-send`, which waits for it.
async fn invoke_an_action(bus: &str, running: &mut Running<Notifications>) {
    let mut waiting = notify_send(
        bus,
        &[
            "--print-id",
            "--action=open=Open",
            "--activation-token-fd=1",
            "Choose",
            "Something",
        ],
    );
    let mut output = BufReader::new(waiting.stdout.take().unwrap());
    let (first_line, mut output) = timeout(
        PATIENCE,
        spawn_blocking(move || {
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            (line, output)
        }),
    )
    .await
    .expect("notify-send printed no id")
    .unwrap();
    let action_id: u32 = first_line.trim().parse().unwrap();
    until(&mut running.snapshot, |state| has(state, action_id)).await;
    running.mailbox.act(Invoke {
        notification_id: NotificationId(action_id),
        action_id: "open".into(),
        token: Some("e2e-token".into()),
    });
    let rest = timeout(
        PATIENCE,
        spawn_blocking(move || {
            let mut rest = String::new();
            output.read_to_string(&mut rest).unwrap();
            (rest, waiting.wait().unwrap())
        }),
    )
    .await
    .expect("notify-send didn't hear the action")
    .unwrap();
    println!("notify-send --action after the invocation: {rest:?}");
    assert!(rest.1.success());
    let lines: Vec<&str> = rest.0.lines().collect();
    assert_eq!(lines, ["e2e-token", "open"]);
    until(&mut running.snapshot, |state| !has(state, action_id)).await;
}

#[tokio::test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn notify_send_reaches_the_service_and_hears_back() {
    LocalSet::new().run_until(scenario()).await;
}

async fn scenario() {
    let session = Session::require();
    let bus = session.session_bus();
    let dir = TempDir::new().unwrap();
    let mut running = Running::<Notifications>::start(NotificationsConfig::new(
        bus.clone(),
        Some(dir.path().join("notifications.json")),
    ));
    running
        .mailbox
        .demand(Demand::default().place(NotificationServer::default()));
    timeout(PATIENCE, running.until_available())
        .await
        .expect("never available");
    until(&mut running.snapshot, |state| state.serving).await;

    // a notification with hints, and its id
    let printed = run_notify_send(
        &bus,
        &[
            "--print-id",
            "--app-name=e2e",
            "--urgency=critical",
            "--app-icon=dialog-information",
            "--icon=/tmp/atria e2e.png",
            "--hint=string:desktop-entry:org.example.E2e",
            "Summary",
            "Body",
        ],
    )
    .await;
    println!("notify-send --print-id: {printed:?}");
    let id: u32 = printed.trim().parse().unwrap();
    let state = until(&mut running.snapshot, |state| has(state, id)).await;
    let notification = &state.notifications[0];
    println!("state: {notification:#?}");
    assert_eq!(notification.app_name, "e2e");
    assert_eq!(
        (notification.summary.as_str(), notification.body.as_str()),
        ("Summary", "Body")
    );
    assert_eq!(notification.urgency, Urgency::Critical);
    assert_eq!(
        notification.app_icon,
        Some(Icon::Name("dialog-information".into()))
    );
    assert_eq!(
        notification.image,
        Some(Image::Icon(Icon::Path("/tmp/atria e2e.png".into())))
    );
    assert_eq!(
        notification.desktop_entry.as_deref(),
        Some("org.example.E2e")
    );
    assert!(notification.banner);

    // replaced in place, from another connection with the same app name
    let replaced = run_notify_send(
        &bus,
        &[
            "--print-id",
            "--app-name=e2e",
            &format!("--replace-id={id}"),
            "Summary 2",
            "Body 2",
        ],
    )
    .await;
    println!("notify-send --replace-id={id}: {replaced:?}");
    assert_eq!(replaced.trim(), id.to_string());
    until(&mut running.snapshot, |state| {
        state.notifications.len() == 1 && state.notifications[0].summary == "Summary 2"
    })
    .await;

    invoke_an_action(&bus, &mut running).await;

    // an expiry closes it, which ends notify-send's wait; it stays in the history
    let expired = run_notify_send(
        &bus,
        &["--print-id", "--wait", "--expire-time=300", "Short"],
    )
    .await;
    println!("notify-send --wait --expire-time=300: {expired:?}");
    let expired_id: u32 = expired.trim().parse().unwrap();
    let state = until(&mut running.snapshot, |state| {
        state.notifications.iter().any(|notification| {
            notification.id == NotificationId(expired_id) && !notification.banner
        })
    })
    .await;
    println!(
        "ids after the expiry: {:?}",
        state
            .notifications
            .iter()
            .map(|n| n.id.0)
            .collect::<Vec<_>>()
    );

    running.shutdown().await;
}
