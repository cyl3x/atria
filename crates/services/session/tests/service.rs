//! The session service on the actor runtime, against a fake logind on a private
//! `dbus-daemon`: which permission it publishes for each action, how each of logind's answers maps, the
//! actions it takes interactively, a logind that isn't there yet, and what it follows only
//! while a window reads the actions. Nothing reaches the real system bus, and nothing is powered
//! off. Each test runs on a `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::time::Duration;

use atria_core::Availability;
use atria_core::actor::Demand;
use atria_headless_fakes::logind::{Answer, Logind, OTHER_SESSION_PATH};
use atria_session::{
    Backends, Perform, Session, SessionAction, SessionActionKind, SessionPermission, SessionState,
};
use atria_test_support::PrivateBus;
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::timeout;

/// A wait that should end fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(60);

/// Polls `done` until it holds, failing the test after [`PATIENCE`].
async fn until_true(mut done: impl FnMut() -> bool) {
    timeout(PATIENCE, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("never happened");
}

/// The shared fake logind, and the lines of the calls that changed something, in order.
async fn fake_logind(
    bus: &PrivateBus,
    can: [&str; 4],
) -> (Logind, mpsc::UnboundedReceiver<String>) {
    let (logind, actions) = Logind::start(&bus.address, Logind::permissive())
        .await
        .unwrap();
    logind.set_can(answers(can)).await;
    (logind, actions)
}

/// What the `Can…` calls answer: power off, reboot, suspend, hibernate.
fn answers(can: [&str; 4]) -> [Answer; 4] {
    can.map(|text| match text {
        "yes" => Answer::Yes,
        "no" => Answer::No,
        "challenge" => Answer::Challenge,
        _ => Answer::Na,
    })
}

type Running = atria_test_support::Running<Session>;

fn start(bus: &PrivateBus) -> Running {
    Running::start(Backends {
        system_bus: bus.address.clone(),
    })
}

/// A window that reads the actions.
fn reading(running: &Running) {
    running
        .mailbox
        .demand(Demand::default().read(SessionState::ACTIONS));
}

fn published(running: &Running) -> SessionState {
    (*running.snapshot.borrow().value).clone()
}

/// Runs a test body on a `LocalSet`, where the actor runs.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

/// The state with what logind lets the user do with each action: `y` (yes), `a` (after a
/// password) or `n` (no), in the order power off, reboot, suspend, hibernate, log out.
fn state(permissions: [char; 5]) -> SessionState {
    SessionState {
        actions: SessionActionKind::ALL
            .into_iter()
            .zip(permissions)
            .map(|(action, permission)| SessionAction {
                id: action,
                permission: match permission {
                    'y' => SessionPermission::Yes,
                    'a' => SessionPermission::Authenticate,
                    _ => SessionPermission::No,
                },
                inhibitors: Vec::new(),
            })
            .collect(),
    }
}

#[tokio::test]
async fn logind_answers_are_a_permission_and_each_action_goes_to_logind_interactively() {
    local!(async {
        let bus = PrivateBus::start();
        let (_logind, mut actions) = fake_logind(&bus, ["yes", "challenge", "na", "no"]).await;
        let mut running = start(&bus);
        running.until_available().await;
        // the actions that aren't permitted are sent too: a config calls `perform` to override
        assert_eq!(published(&running), state(['y', 'a', 'n', 'n', 'y']));

        for action in SessionActionKind::ALL {
            running.mailbox.act(Perform { action_id: action });
        }
        let mut received = Vec::new();
        for _ in 0..5 {
            received.push(
                timeout(PATIENCE, actions.recv())
                    .await
                    .expect("no action arrived")
                    .unwrap(),
            );
        }
        // actions of different kinds run side by side: no order between them
        received.sort();
        assert_eq!(
            received,
            [
                "Hibernate interactive=true",
                "PowerOff interactive=true",
                "Reboot interactive=true",
                "Suspend interactive=true",
                "Terminate 1"
            ]
        );
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn log_out_ends_the_session_of_the_shell_and_no_other() {
    local!(async {
        let bus = PrivateBus::start();
        let (_logind, mut actions) = fake_logind(&bus, ["yes"; 4]).await;
        let mut running = start(&bus);
        running.until_available().await;

        running.mailbox.act(Perform {
            action_id: SessionActionKind::LogOut,
        });
        let done = timeout(PATIENCE, actions.recv())
            .await
            .expect("no action arrived")
            .unwrap();
        assert_eq!(done, "Terminate 1");
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
        assert!(actions.try_recv().is_err(), "another call went to logind");
    });
}

#[tokio::test]
async fn without_logind_the_service_waits_and_asks_again() {
    local!(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        running.until_unavailable().await;
        assert_eq!(published(&running), SessionState::default());

        let (_logind, _actions) = fake_logind(&bus, ["yes", "yes", "yes", "yes"]).await;
        // watching the bus, not polling
        timeout(Duration::from_secs(2), running.until_available())
            .await
            .expect("logind appeared, and the service didn't notice at once");
        assert_eq!(published(&running), state(['y'; 5]));
        running.shutdown().await;
    });
}

#[tokio::test]
async fn an_action_sent_while_logind_is_missing_is_not_taken_when_it_comes() {
    local!(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        running.until_unavailable().await;
        running.mailbox.act(Perform {
            action_id: SessionActionKind::PowerOff,
        });

        let (_logind, mut actions) = fake_logind(&bus, ["yes"; 4]).await;
        running.until_available().await;
        assert!(
            timeout(Duration::from_millis(1_000), actions.recv())
                .await
                .is_err(),
            "a power-off that was asked for while logind was away went through"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_logind_that_never_answers_an_action_holds_up_neither_another_action_nor_the_stop() {
    local!(async {
        let bus = PrivateBus::start();
        let (logind, mut actions) = fake_logind(&bus, ["yes"; 4]).await;
        logind.hang_on_power_off().await;
        let mut running = start(&bus);
        running.until_available().await;

        running.mailbox.act(Perform {
            action_id: SessionActionKind::PowerOff,
        });
        let first = timeout(PATIENCE, actions.recv()).await.unwrap().unwrap();
        assert_eq!(first, "PowerOff interactive=true");
        running.mailbox.act(Perform {
            action_id: SessionActionKind::Suspend,
        });
        let second = timeout(Duration::from_secs(1), actions.recv())
            .await
            .expect("another action waited for the hung one")
            .unwrap();
        assert_eq!(second, "Suspend interactive=true");

        // a hung call is no reason to ignore the stop
        timeout(PATIENCE, running.shutdown())
            .await
            .expect("the stop waited for the hung call");
    });
}

#[tokio::test]
async fn a_session_that_goes_away_makes_the_answers_be_read_again_while_they_are_read() {
    local!(async {
        let bus = PrivateBus::start();
        // the old session is still closing: logind answers `challenge` for reboot and power off
        let (logind, _actions) = fake_logind(&bus, ["challenge", "challenge", "yes", "no"]).await;
        let mut running = start(&bus);
        reading(&running);
        running.until_available().await;
        assert_eq!(published(&running), state(['a', 'a', 'y', 'n', 'y']));

        logind.set_can(answers(["yes", "yes", "yes", "no"])).await;
        logind.session_removed("2", OTHER_SESSION_PATH).await;

        let wanted = state(['y', 'y', 'y', 'n', 'y']);
        atria_test_support::until(&mut running.snapshot, |published| **published == wanted).await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn nothing_is_followed_while_no_window_reads_the_actions() {
    local!(async {
        let bus = PrivateBus::start();
        let (logind, _actions) = fake_logind(&bus, ["yes", "yes", "yes", "no"]).await;
        let mut running = start(&bus);
        running.until_available().await;
        running.settled().await;
        assert_eq!(logind.power_off_reads(), 1);

        logind.session_removed("2", OTHER_SESSION_PATH).await;
        running.settled().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(logind.power_off_reads(), 1, "a signal woke the service");

        // a window that starts to read gets the answers fresh
        logind.set_can(answers(["no", "no", "no", "no"])).await;
        reading(&running);
        let wanted = state(['n', 'n', 'n', 'n', 'y']);
        atria_test_support::until(&mut running.snapshot, |published| **published == wanted).await;

        // and one that stops leaves the signals
        running.mailbox.demand(Demand::default());
        running.settled().await;
        let reads = logind.power_off_reads();
        logind.session_removed("3", OTHER_SESSION_PATH).await;
        running.settled().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(logind.power_off_reads(), reads, "a signal woke the service");
        running.shutdown().await;
    });
}

#[tokio::test]
async fn between_changes_the_answers_are_read_once_and_the_service_keeps_running() {
    local!(async {
        let bus = PrivateBus::start();
        let (logind, _actions) = fake_logind(&bus, ["yes", "yes", "yes", "no"]).await;
        let mut running = start(&bus);
        reading(&running);
        running.until_available().await;
        running.settled().await;
        // a run that failed and restarted would have read them again after its backoff (500 ms)
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        assert_eq!(logind.power_off_reads(), 2, "the start and the first read");
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_change_of_block_inhibited_makes_the_answers_be_read_again() {
    local!(async {
        let bus = PrivateBus::start();
        // another user's block inhibitor: logind answers `challenge` for reboot and power off
        let (logind, _actions) = fake_logind(&bus, ["challenge", "challenge", "yes", "no"]).await;
        let mut running = start(&bus);
        reading(&running);
        running.until_available().await;
        assert_eq!(published(&running), state(['a', 'a', 'y', 'n', 'y']));
        running.settled().await;
        let before = logind.power_off_reads();

        logind.set_can(answers(["yes", "yes", "yes", "no"])).await;
        logind
            .set_holders(&[("sleep", "someone", "a block", "block")])
            .await;

        let wanted = state(['y', 'y', 'y', 'n', 'y']).actions;
        // the sleep lock is listed on suspend and hibernate, which the other tests don't look at
        atria_test_support::until(&mut running.snapshot, |published| {
            published
                .actions
                .iter()
                .map(|action| action.permission)
                .eq(wanted.iter().map(|action| action.permission))
                && !published.actions[2].inhibitors.is_empty()
        })
        .await;
        assert_eq!(
            logind.power_off_reads(),
            before + 1,
            "read once for the change"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn the_answers_are_read_at_once_not_one_after_the_other() {
    const DELAY: Duration = Duration::from_millis(400);
    local!(async {
        let bus = PrivateBus::start();
        let (logind, _actions) = fake_logind(&bus, ["yes", "yes", "yes", "yes"]).await;
        logind.slow_can(DELAY).await;
        let started = std::time::Instant::now();
        let mut running = start(&bus);
        running.until_available().await;
        let took = started.elapsed();
        assert!(took >= DELAY, "each answer waited: {took:?}");
        assert!(took < 2 * DELAY, "four answers took {took:?}");
        running.shutdown().await;
    });
}

/// The `application: reason` lines each action lists, power-off first.
fn blockers(state: &SessionState) -> Vec<Vec<String>> {
    state
        .actions
        .iter()
        .map(|action| {
            action
                .inhibitors
                .iter()
                .map(|inhibitor| format!("{}: {}", inhibitor.application, inhibitor.reason))
                .collect()
        })
        .collect()
}

#[tokio::test]
async fn a_block_lock_is_listed_on_the_actions_it_covers_and_leaves_with_the_lock() {
    local!(async {
        let bus = PrivateBus::start();
        let (logind, _actions) = fake_logind(&bus, ["yes"; 4]).await;
        let mut running = start(&bus);
        reading(&running);
        running.until_available().await;
        assert_eq!(
            blockers(&published(&running)),
            vec![Vec::<String>::new(); 5]
        );

        // a delay lock on sleep (NetworkManager holds one) blocks nothing
        logind
            .set_holders(&[
                ("shutdown", "Firefox", "downloading", "block"),
                ("sleep", "NetworkManager", "preparing", "delay"),
                ("shutdown:idle", "Backup", "copying", "block-weak"),
            ])
            .await;
        atria_test_support::until(&mut running.snapshot, |published| {
            !published.actions[0].inhibitors.is_empty()
        })
        .await;
        let firefox = vec!["Firefox: downloading".to_owned()];
        assert_eq!(
            blockers(&published(&running)),
            [firefox.clone(), firefox, vec![], vec![], vec![]]
        );

        // a delay lock alone lists nowhere
        logind
            .set_holders(&[("sleep", "NetworkManager", "preparing", "delay")])
            .await;
        atria_test_support::until(&mut running.snapshot, |published| {
            published.actions[0].inhibitors.is_empty()
        })
        .await;
        assert_eq!(
            blockers(&published(&running)),
            vec![Vec::<String>::new(); 5]
        );

        logind
            .set_holders(&[
                ("sleep:shutdown", "Editor", "unsaved\nfile", "block"),
                ("sleep", "Player", "a film", "block"),
            ])
            .await;
        atria_test_support::until(&mut running.snapshot, |published| {
            !published.actions[2].inhibitors.is_empty()
        })
        .await;
        let both = vec![
            "Editor: unsaved file".to_owned(),
            "Player: a film".to_owned(),
        ];
        let editor = vec!["Editor: unsaved file".to_owned()];
        assert_eq!(
            blockers(&published(&running)),
            [editor.clone(), editor, both.clone(), both, vec![]]
        );

        logind.set_holders(&[]).await;
        atria_test_support::until(&mut running.snapshot, |published| {
            published.actions[2].inhibitors.is_empty()
        })
        .await;
        assert_eq!(
            blockers(&published(&running)),
            vec![Vec::<String>::new(); 5]
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn inhibitors_are_listed_only_while_a_lock_that_can_block_is_held() {
    local!(async {
        let bus = PrivateBus::start();
        let (logind, _actions) = fake_logind(&bus, ["yes"; 4]).await;
        let mut running = start(&bus);
        reading(&running);
        running.until_available().await;
        running.settled().await;
        assert_eq!(
            logind.list_inhibitors_calls(),
            0,
            "listed with no lock held"
        );

        // idle and key locks name neither shutdown nor sleep
        logind
            .set_holders(&[("idle:handle-power-key", "Player", "a film", "block")])
            .await;
        let before = logind.power_off_reads();
        until_true(|| logind.power_off_reads() > before).await;
        running.settled().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(logind.list_inhibitors_calls(), 0, "listed for an idle lock");

        logind
            .set_holders(&[("shutdown", "Firefox", "downloading", "block")])
            .await;
        atria_test_support::until(&mut running.snapshot, |published| {
            !published.actions[0].inhibitors.is_empty()
        })
        .await;
        assert_eq!(
            logind.list_inhibitors_calls(),
            1,
            "listed once for the change"
        );
        running.shutdown().await;
    });
}
