//! The lock service on the actor runtime: the state machine as the UI thread and the user drive
//! it, the methods' helpers (fake ones, scripts that speak the helper's protocol), the marker that
//! makes a restarted shell lock again, and logind's `Lock` signal and `PrepareForSleep` against a
//! fake logind on a private `dbus-daemon`. Nothing reaches PAM, the real system bus, or a
//! compositor; the compositor is a [`FakePlatform`]. Each test runs on a `LocalSet`, where actors
//! run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::assert_matches;
use std::fs;
use std::ops::{Deref, DerefMut};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use atria_core::actor::Demand;
use atria_core::definition::{AttemptValue, Project as _, Service as _, Value, Wants};
use atria_core::ui::{LockScreen, LockState as CompositorLock};
use atria_core::{Availability, UnavailableReason};
use atria_lock::{
    Answer, Backends, Lock, LockAction, LockConfig, LockFailure, LockFailureReason, LockPhase,
    LockState, LockView, MessageKind, MethodSpec, MethodState, Prompt, Timing,
};
use atria_test_support::{FakePlatform, PrivateBus, until};
use tempfile::TempDir;
use tokio::task::LocalSet;
use tokio::time::timeout;

mod common;

use common::{ASK, FakeLogind, Methods, PASSWORD, gone, until_true};

/// The running lock, with its fakes and the marker file it keeps.
struct Fixture {
    running: atria_test_support::Running<Lock>,
    platform: FakePlatform,
    methods: Methods,
    marker: PathBuf,
    _dir: TempDir,
}

impl Fixture {
    async fn shutdown(self) {
        self.running.shutdown().await;
    }
}

impl Deref for Fixture {
    type Target = atria_test_support::Running<Lock>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl DerefMut for Fixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

/// What a test chooses about its lock; the rest is fixed.
struct Setup {
    system_bus: Option<String>,
    marker_exists: bool,
    methods: Methods,
    specs: Vec<MethodSpec>,
    timing: Timing,
    platform: FakePlatform,
}

impl Setup {
    /// One typed method, `password`, whose helper checks for `right`.
    fn new() -> Self {
        let methods = Methods::new();
        methods.install("password", PASSWORD);
        let specs = vec![Methods::spec("password", false)];
        Self {
            system_bus: None,
            marker_exists: false,
            methods,
            specs,
            timing: Timing::default(),
            platform: FakePlatform::new(),
        }
    }

    fn bus(mut self, bus: &PrivateBus) -> Self {
        self.system_bus = Some(bus.address.clone());
        self
    }

    fn marked(mut self) -> Self {
        self.marker_exists = true;
        self
    }

    /// A passive method `id`, whose helper runs `script`.
    fn passive(mut self, id: &str, script: &str) -> Self {
        self.methods.install(id, script);
        self.specs.push(Methods::spec(id, true));
        self
    }

    fn typed(self, script: &str) -> Self {
        self.methods.install("password", script);
        self
    }

    fn timing(mut self, deadline: u64, backoff: u64) -> Self {
        self.timing = Timing {
            deadline: Duration::from_millis(deadline),
            gap: Duration::from_millis(100),
            backoff: Duration::from_millis(backoff),
        };
        self
    }

    fn start(self) -> Fixture {
        let dir = TempDir::new().unwrap();
        let marker = dir.path().join("atria").join("wayland-1").join("locked");
        if self.marker_exists {
            fs::create_dir_all(marker.parent().unwrap()).unwrap();
            fs::write(&marker, "locked\n").unwrap();
        }
        let config = LockConfig::new(
            Backends {
                system_bus: self.system_bus,
                marker: Some(marker.clone()),
                started: Instant::now(),
            },
            self.methods.helper(),
            self.specs,
            self.platform.ui(),
        )
        .with_timing(self.timing)
        .with_service_dirs(self.methods.service_dirs());
        Fixture {
            running: atria_test_support::Running::start(config),
            platform: self.platform,
            methods: self.methods,
            marker,
            _dir: dir,
        }
    }
}

macro_rules! local {
    ($(#[$meta:meta])* async fn $name:ident() $body:block) => {
        $(#[$meta])*
        #[tokio::test]
        async fn $name() {
            LocalSet::new().run_until(async $body).await;
        }
    };
}

async fn phase(running: &mut Fixture, phase: LockPhase) -> LockState {
    until(&mut running.snapshot, |state| state.phase == phase)
        .await
        .value
        .as_ref()
        .clone()
}

fn answer(running: &Fixture, text: &str) {
    running.mailbox.act(Answer { text: text.into() });
}

async fn locked(running: &mut Fixture) {
    running.mailbox.act(LockAction);
    phase(running, LockPhase::Locked).await;
}

/// A window that reads the passive methods, or none.
fn windows(running: &Fixture, reading: bool) {
    let wants = if reading {
        Wants::default().read(LockView::METHODS, None)
    } else {
        Wants::default()
    };
    running.mailbox.demand(Demand {
        wants,
        queries: Vec::new(),
    });
}

/// Waits for a state that should come soon, instead of the long patience of the other waits. The
/// bound fails a state that never comes sooner; it measures nothing, so it allows for a machine
/// that runs the whole workspace's tests at once.
async fn soon(running: &mut Fixture, what: &str, check: impl Fn(&LockState) -> bool) -> LockState {
    timeout(
        Duration::from_secs(20),
        until(&mut running.snapshot, |state| check(state)),
    )
    .await
    .unwrap_or_else(|_| panic!("{what}: {:?}", *running.snapshot.borrow()))
    .value
    .as_ref()
    .clone()
}

local! {
    async fn a_lock_waits_for_the_compositor_and_only_the_right_password_unlocks() {
        let setup = Setup::new();
        setup.platform.confirm_at_once(false);
        let mut running = setup.start();
        running.until_available().await;
        let state = running.snapshot.borrow().value.as_ref().clone();
        assert_eq!(state.phase, LockPhase::Unlocked);
        assert_eq!(state.prompt.label, "password", "the method's own label before it asks");
        assert_eq!(running.platform.count("watchdog"), 1);

        running.mailbox.act(LockAction);
        phase(&mut running, LockPhase::Locking).await;
        // an answer before the compositor locked is dropped, not kept for later
        answer(&running, "right");
        running.platform.report(CompositorLock::Locked);
        let state = phase(&mut running, LockPhase::Locked).await;
        assert!(!state.checking && !state.awaiting);
        assert_eq!(state.failure, None);
        assert_eq!(state.prompt.label, "password");
        assert_eq!(running.methods.starts("password"), 0, "no helper before an answer");

        answer(&running, "wrong");
        let state = until(&mut running.snapshot, |state| state.failures == 1).await;
        assert_eq!(state.phase, LockPhase::Locked);
        assert_eq!(state.failure, Some(LockFailure::WrongSecret));
        assert!(!state.checking);
        assert_eq!(state.notices.len(), 1, "what the module said stays");
        assert_eq!(running.platform.count("unlock"), 0);

        answer(&running, "right");
        let state = phase(&mut running, LockPhase::Unlocking).await;
        assert_eq!(state.failure, None);
        // the platform unlocks on the service's say, and tells
        until_true(|| running.platform.count("unlock") == 1).await;
        running.platform.report(CompositorLock::Unlocked);
        let state = phase(&mut running, LockPhase::Unlocked).await;
        assert_eq!(
            LockState {
                prompt: Prompt::default(),
                ..state
            },
            LockState::default()
        );
        running.shutdown().await;
    }
}

local! {
    async fn a_refused_lock_is_unlocked_says_so_and_the_next_lock_asks_again() {
        let mut running = Setup::new().start();
        running.platform.refuse(Some("no lock window"));
        running.until_available().await;
        running.mailbox.act(LockAction);
        let state = until(&mut running.snapshot, |state| {
            state.failure == Some(LockFailure::Refused)
        })
        .await;
        assert_eq!(state.phase, LockPhase::Unlocked);
        assert!(!running.marker.exists(), "a refused lock leaves no marker");
        assert_eq!(running.platform.count("lock"), 1);

        // the next lock asks the compositor again, whatever the last one said
        running.platform.refuse(None);
        running.mailbox.act(LockAction);
        phase(&mut running, LockPhase::Locked).await;
        assert_eq!(running.platform.count("lock"), 2);
        running.shutdown().await;
    }
}

local! {
    async fn a_refusal_the_platform_reports_later_is_the_same() {
        let setup = Setup::new();
        setup.platform.confirm_at_once(false);
        let mut running = setup.start();
        running.until_available().await;
        running.mailbox.act(LockAction);
        phase(&mut running, LockPhase::Locking).await;
        running.platform.report(CompositorLock::Refused);
        let state = phase(&mut running, LockPhase::Unlocked).await;
        assert_eq!(state.failure, Some(LockFailure::Refused));
        running.shutdown().await;
    }
}

local! {
    async fn the_marker_exists_while_the_session_is_locked_and_only_then() {
        let mut running = Setup::new().start();
        running.until_available().await;
        assert!(!running.marker.exists());
        locked(&mut running).await;
        assert!(running.marker.exists());
        let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&running.marker), 0o600);
        assert_eq!(mode(running.marker.parent().unwrap()), 0o700);
        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;
        running.settled().await;
        assert!(running.marker.exists(), "until the compositor has unlocked");
        running.platform.report(CompositorLock::Unlocked);
        phase(&mut running, LockPhase::Unlocked).await;
        assert!(!running.marker.exists());
        running.shutdown().await;
    }
}

local! {
    async fn the_marker_is_written_when_it_changes_and_not_at_every_report() {
        let mut running = Setup::new().start();
        running.until_available().await;
        locked(&mut running).await;
        let long_ago = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let file = fs::File::options().write(true).open(&running.marker).unwrap();
        file.set_modified(long_ago).unwrap();
        for _ in 0..5 {
            running.platform.activity();
            running.platform.screen(LockScreen {
                keyboard_elsewhere: false,
                presented: true,
            });
        }
        running.settled().await;
        assert_eq!(
            fs::metadata(&running.marker).unwrap().modified().unwrap(),
            long_ago,
            "the file was written again"
        );
        running.shutdown().await;
    }
}

local! {
    async fn a_shell_that_started_with_the_marker_locks_again() {
        let setup = Setup::new().marked();
        setup.platform.confirm_at_once(false);
        let mut running = setup.start();
        running.until_available().await;
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locking);
        until_true(|| running.platform.count("lock") == 1).await;
        running.platform.report(CompositorLock::Locked);
        phase(&mut running, LockPhase::Locked).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_compositor_that_is_locked_already_is_not_asked_to_lock_and_keeps_its_marker() {
        let setup = Setup::new().marked();
        setup.platform.report(CompositorLock::Locked);
        let mut running = setup.start();
        running.until_available().await;
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        assert_eq!(running.platform.count("lock"), 0);
        assert!(running.marker.exists());
        // and the password unlocks it
        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_refused_relock_keeps_its_marker_and_the_next_window_locks_again() {
        let setup = Setup::new().marked();
        setup.platform.refuse(Some("no lock window"));
        let mut running = setup.start();
        running.until_available().await;
        let state = until(&mut running.snapshot, |state| {
            state.failure == Some(LockFailure::Refused)
        })
        .await;
        assert_eq!(state.phase, LockPhase::Unlocked);
        assert!(running.marker.exists(), "the compositor may still be locked");

        running.platform.refuse(None);
        windows(&running, true);
        phase(&mut running, LockPhase::Locked).await;
        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;
        running.platform.report(CompositorLock::Unlocked);
        phase(&mut running, LockPhase::Unlocked).await;
        assert!(!running.marker.exists());
        running.shutdown().await;
    }
}

local! {
    async fn a_lock_made_with_no_lock_window_is_held_until_a_method_unlocks() {
        // the platform takes the lock although no output shows a lock window, as it does while
        // an output is away, and confirms it: nothing in the lock lets go of it
        let mut running = Setup::new().start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "wrong");
        until(&mut running.snapshot, |state| state.failures == 1).await;
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        assert_eq!(running.platform.count("unlock"), 0);
        assert!(running.marker.exists());
        running.shutdown().await;
    }
}

local! {
    async fn a_lock_still_happens_when_the_marker_cannot_be_written() {
        let setup = Setup::new();
        let mut running = setup.start();
        // a file where the marker's directory should be
        fs::create_dir_all(running.marker.parent().unwrap().parent().unwrap()).unwrap();
        fs::write(running.marker.parent().unwrap(), "in the way").unwrap();
        running.until_available().await;
        locked(&mut running).await;
        assert!(!running.marker.exists());
        running.shutdown().await;
    }
}

local! {
    async fn the_relock_does_not_wait_for_a_logind_that_is_slow_to_answer() {
        // a bus that takes connections and never answers the handshake
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("bus");
        let _silent = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let mut setup = Setup::new().marked();
        setup.system_bus = Some(format!("unix:path={}", socket.display()));
        setup.platform.confirm_at_once(false);
        let mut running = setup.start();
        let quickly = Duration::from_secs(2);
        timeout(quickly, running.until_available())
            .await
            .expect("available before logind answered");
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locking);
        running.platform.report(CompositorLock::Locked);
        timeout(quickly, phase(&mut running, LockPhase::Locked))
            .await
            .expect("the compositor's report waited for logind");
        running.shutdown().await;
    }
}

local! {
    async fn a_lock_that_cannot_be_unlocked_keeps_the_service_unavailable_and_unlocked() {
        // the typed method's PAM service isn't installed
        let setup = Setup::new();
        fs::remove_file(setup.methods.path("pam.d").join("password")).unwrap();
        let mut running = setup.start();
        let unavailable = running.until_unavailable().await;
        assert_matches!(
                unavailable,
                Availability::Unavailable { reason: UnavailableReason::NotConfigured, .. }
            );
        running.mailbox.act(LockAction);
        assert_eq!(*running.snapshot.borrow().value, LockState::default());
        assert_eq!(running.platform.count("lock"), 0);

        // and it starts when the service file appears
        fs::write(running.methods.path("pam.d").join("password"), "").unwrap();
        running.until_available().await;
        running.shutdown().await;
    }
}

local! {
    async fn without_the_helper_the_service_is_unavailable_and_locks_nothing() {
        let setup = Setup::new();
        fs::remove_file(setup.methods.helper()).unwrap();
        let mut running = setup.start();
        running.until_unavailable().await;
        running.mailbox.act(LockAction);
        assert_eq!(*running.snapshot.borrow().value, LockState::default());
        // an answer is refused at once, never queued to run late
        let answer = running.call(typed("right"));
        assert_eq!(running.attempt_ended(&answer).await.failure::<LockFailureReason>().map(|failure| failure.reason), Some(LockFailureReason::Unavailable));
        assert_eq!(*running.snapshot.borrow().value, LockState::default());
        running.shutdown().await;
    }
}

local! {
    async fn a_platform_that_reports_nothing_is_a_start_that_fails_and_is_retried() {
        // a Ui whose requests are dropped, as at the end of a shell's life
        let methods = Methods::new();
        methods.install("password", PASSWORD);
        let config = LockConfig::new(
            Backends {
                system_bus: None,
                marker: None,
                started: Instant::now(),
            },
            methods.helper(),
            vec![Methods::spec("password", false)],
            atria_core::ui::Ui::new(drop),
        )
        .with_service_dirs(methods.service_dirs());
        let mut running = atria_test_support::Running::<Lock>::start(config);
        let availability = running.until_unavailable().await;
        assert_matches!(availability, Availability::Unavailable { reason: UnavailableReason::Restarting | UnavailableReason::Starting, .. });
        running.shutdown().await;
    }
}

local! {
    async fn logind_locks_the_session_and_does_not_unlock_it() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let mut running = Setup::new().bus(&bus).start();
        running.until_available().await;
        logind.connected().await;
        logind.session_signal("Lock").await;
        phase(&mut running, LockPhase::Locked).await;

        // its other signal, and a repeated lock, change nothing
        logind.session_signal("Unlock").await;
        logind.session_signal("Lock").await;
        answer(&running, "wrong");
        until(&mut running.snapshot, |state| state.failures == 1).await;
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        assert_eq!(running.platform.count("unlock"), 0);
        running.shutdown().await;
    }
}

/// Waits until the session's hints are `expected`.
async fn hinted(logind: &FakeLogind, expected: &[bool]) {
    until_true(|| logind.hints() == expected).await;
}

local! {
    async fn the_session_is_hinted_locked_while_it_is_locked() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let setup = Setup::new().bus(&bus);
        setup.platform.confirm_at_once(false);
        let mut running = setup.start();
        running.until_available().await;
        logind.connected().await;

        running.mailbox.act(LockAction);
        phase(&mut running, LockPhase::Locking).await;
        running.settled().await;
        assert!(logind.hints().is_empty(), "not before it is locked");
        running.platform.report(CompositorLock::Locked);
        phase(&mut running, LockPhase::Locked).await;
        hinted(&logind, &[true]).await;

        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;
        running.platform.report(CompositorLock::Unlocked);
        phase(&mut running, LockPhase::Unlocked).await;
        hinted(&logind, &[true, false]).await;
        // and nothing else follows
        running.settled().await;
        assert_eq!(logind.hints(), [true, false]);
        running.shutdown().await;
    }
}

local! {
    async fn a_shell_that_relocks_hints_the_lock_whether_logind_answered_before_or_after() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let mut running = Setup::new().bus(&bus).marked().start();
        running.until_available().await;
        phase(&mut running, LockPhase::Locked).await;
        hinted(&logind, &[true]).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_shell_outside_every_session_follows_the_users_graphical_one() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start_with(&bus, true).await;
        let mut running = Setup::new().bus(&bus).start();
        running.until_available().await;
        logind.connected().await;
        logind.session_signal("Lock").await;
        phase(&mut running, LockPhase::Locked).await;
        running.shutdown().await;
    }
}

/// A report that every lock window has drawn.
fn drew(running: &Fixture) {
    running.platform.screen(LockScreen {
        keyboard_elsewhere: false,
        presented: true,
    });
}

/// Waits until the inhibitor `index` was let go.
async fn released(logind: &FakeLogind, index: usize) {
    until_true(|| logind.released_at(index)).await;
}

local! {
    async fn a_sleep_holds_logind_until_the_session_is_locked_and_its_windows_drew() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let setup = Setup::new().bus(&bus);
        setup.platform.confirm_at_once(false);
        let mut running = setup.start();
        running.until_available().await;
        logind.connected().await;
        assert_eq!(logind.taken(), 1, "the delay inhibitor is taken up front");
        assert!(!logind.released_at(0));

        logind.prepare_for_sleep(true).await;
        phase(&mut running, LockPhase::Locking).await;
        assert!(!logind.released_at(0), "not before the lock is confirmed");
        running.platform.report(CompositorLock::Locked);
        phase(&mut running, LockPhase::Locked).await;
        // the compositor says locked before a lock window is on screen
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!logind.released_at(0), "not before the lock windows drew");
        drew(&running);
        released(&logind, 0).await;

        logind.prepare_for_sleep(false).await;
        until_true(|| logind.taken() >= 2).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_sleep_after_the_lock_windows_drew_releases_logind_at_once() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let mut running = Setup::new().bus(&bus).start();
        running.until_available().await;
        logind.connected().await;
        locked(&mut running).await;
        drew(&running);
        running.settled().await;

        logind.prepare_for_sleep(true).await;
        timeout(Duration::from_millis(1500), released(&logind, 0))
            .await
            .expect("held although the lock is on screen");
        running.shutdown().await;
    }
}

local! {
    async fn a_lock_window_that_never_draws_holds_logind_for_two_seconds_only() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let mut running = Setup::new().bus(&bus).start();
        running.until_available().await;
        logind.connected().await;
        logind.prepare_for_sleep(true).await;
        phase(&mut running, LockPhase::Locked).await;
        let locked_at = Instant::now();

        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!logind.released_at(0), "released before the bound");
        released(&logind, 0).await;
        let held = locked_at.elapsed();
        assert!(
            held >= Duration::from_millis(1800) && held < Duration::from_secs(4),
            "held {held:?}"
        );
        running.shutdown().await;
    }
}

local! {
    async fn a_bus_without_logind_leaves_the_service_running_and_it_connects_when_logind_comes() {
        let bus = PrivateBus::start();
        let mut running = Setup::new().bus(&bus).start();
        running.until_available().await;
        locked(&mut running).await;

        // logind appears later: the next try finds it, and the lock that is held is hinted
        let logind = FakeLogind::start(&bus).await;
        timeout(Duration::from_secs(10), logind.connected())
            .await
            .expect("logind was never tried again");
        hinted(&logind, &[true]).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_logind_that_goes_away_is_connected_again() {
        let mut bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let mut running = Setup::new().bus(&bus).start();
        running.until_available().await;
        logind.connected().await;
        drop(logind);

        bus.stop();
        bus.restart();
        let logind = FakeLogind::start(&bus).await;
        timeout(Duration::from_secs(20), logind.connected())
            .await
            .expect("the lost connection was never made again");
        logind.session_signal("Lock").await;
        phase(&mut running, LockPhase::Locked).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_helper_that_exits_zero_unlocks() {
        let mut running = Setup::new().typed(&format!("{ASK}exit 0")).start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "anything");
        phase(&mut running, LockPhase::Unlocking).await;
        running.shutdown().await;
    }
}

local! {
    async fn the_refused_code_is_a_wrong_answer_and_the_session_stays_locked() {
        let mut running = Setup::new().typed(&format!("{ASK}exit 1")).start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "anything");
        let state = until(&mut running.snapshot, |state| state.failure.is_some()).await;
        assert_eq!(state.phase, LockPhase::Locked);
        assert_eq!(state.failure, Some(LockFailure::WrongSecret));
        assert!(!state.checking);
        running.shutdown().await;
    }
}

local! {
    async fn a_crashing_helper_is_an_error_and_the_service_keeps_running_and_locked() {
        // SIGKILL dies as a crash does without a core dump, which would land in the machine's
        // coredump store
        let mut running = Setup::new().typed(&format!("{ASK}kill -KILL $$")).start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "anything");
        let state = until(&mut running.snapshot, |state| state.failure.is_some()).await;
        assert_eq!(state.phase, LockPhase::Locked);
        assert_eq!(state.failure, Some(LockFailure::Error));
        assert_eq!(*running.availability.borrow(), Availability::Available);
        // and takes the next attempt
        answer(&running, "again");
        until(&mut running.snapshot, |state| state.failures == 2 && !state.checking).await;
        assert!(running.marker.exists());
        running.shutdown().await;
    }
}

local! {
    async fn a_code_nobody_defined_never_unlocks() {
        for code in [4, 127, 255] {
            let mut running = Setup::new().typed(&format!("{ASK}exit {code}")).start();
            running.until_available().await;
            locked(&mut running).await;
            answer(&running, "anything");
            let state = until(&mut running.snapshot, |state| state.failure.is_some()).await;
            assert_eq!(state.failure, Some(LockFailure::Error), "exit {code}");
            assert_eq!(state.phase, LockPhase::Locked);
            running.shutdown().await;
        }
    }
}

local! {
    async fn a_helper_that_never_exits_is_stopped_at_the_deadline() {
        let setup = Setup::new()
            .typed("echo $$ > \"$D/pid\"; exec sleep 600")
            .timing(500, 100);
        let mut running = setup.start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "anything");
        let state = until(&mut running.snapshot, |state| state.failure.is_some()).await;
        assert_eq!(state.phase, LockPhase::Locked);
        assert_eq!(state.failure, Some(LockFailure::TimedOut));
        let pid: u32 = running.methods.recorded("pid").trim().parse().unwrap();
        until_true(|| gone(pid)).await;
        running.shutdown().await;
    }
}

local! {
    async fn the_answer_reaches_stdin_and_never_the_command_line_or_the_environment() {
        let mut running = Setup::new()
            .typed(
                "echo 'prompt hidden Password: '\nread p\necho \"$p\" > \"$D/stdin\"\n\
                 tr '\\0' ' ' < /proc/$$/cmdline > \"$D/cmdline\"\n\
                 tr '\\0' ' ' < /proc/$$/environ > \"$D/environ\"\nexit 0",
            )
            .start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "s3cret pass");
        phase(&mut running, LockPhase::Unlocking).await;
        assert_eq!(running.methods.recorded("stdin"), "s3cret pass\n");
        let cmdline = running.methods.recorded("cmdline");
        assert!(cmdline.contains("--method"), "{cmdline}");
        assert!(cmdline.contains("password"), "{cmdline}");
        assert!(!cmdline.contains("s3cret"), "{cmdline}");
        assert!(!running.methods.recorded("environ").contains("s3cret"));
        running.shutdown().await;
    }
}

local! {
    async fn an_answer_with_a_newline_is_refused_without_a_helper() {
        let mut running = Setup::new().start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "one\ntwo");
        let state = until(&mut running.snapshot, |state| state.failure.is_some()).await;
        assert_eq!(state.failure, Some(LockFailure::WrongSecret));
        assert_eq!(running.methods.starts("password"), 0);
        running.shutdown().await;
    }
}

local! {
    async fn a_stack_that_asks_twice_is_answered_in_turn_and_awaiting_says_where_it_waits() {
        let mut running = Setup::new()
            .typed(
                "echo 'prompt hidden Password: '\nread p\necho 'info A code was sent'\n\
                 echo 'prompt visible Code: '\nread c\n\
                 [ \"$p\" = right ] && [ \"$c\" = 123456 ] && exit 0\nexit 1",
            )
            .start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "right");
        let state = soon(&mut running, "no second question", |state| state.awaiting).await;
        assert_eq!(state.prompt.label, "Code: ");
        assert!(state.prompt.echo);
        assert!(!state.checking, "checking isn't left true at a later question");
        assert_eq!(state.notices.len(), 1);
        assert!(LockView::project(&state, &()).answerable);

        // a wrong code starts over from the first question
        answer(&running, "000000");
        let state = until(&mut running.snapshot, |state| state.failure.is_some()).await;
        assert_eq!(state.failure, Some(LockFailure::WrongSecret));
        assert!(!state.awaiting);
        assert_eq!(state.prompt.label, "password");

        answer(&running, "right");
        soon(&mut running, "no second question", |state| state.awaiting).await;
        answer(&running, "123456");
        phase(&mut running, LockPhase::Unlocking).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_second_answer_while_the_first_is_checked_is_dropped() {
        let mut running = Setup::new()
            .typed("echo 'prompt hidden Password: '\nread p\nexec sleep 600")
            .start();
        running.until_available().await;
        locked(&mut running).await;
        answer(&running, "first");
        until(&mut running.snapshot, |state| state.checking).await;
        until_true(|| running.methods.starts("password") == 1).await;
        answer(&running, "second");
        running.settled().await;
        assert_eq!(running.methods.starts("password"), 1);
        assert_eq!(running.snapshot.borrow().failures, 0);
        running.shutdown().await;
    }
}

local! {
    async fn five_wrong_answers_make_the_next_ones_wait() {
        let mut running = Setup::new().start();
        running.until_available().await;
        locked(&mut running).await;
        for refused in 1..=5 {
            answer(&running, "wrong");
            until(&mut running.snapshot, |state| state.failures == refused && !state.checking).await;
        }
        let state = running.snapshot.borrow().value.as_ref().clone();
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let end = state.retry_end.expect("the wait has an end");
        assert!(end > wall + 25.0 && end <= wall + 30.0, "{end} at {wall}");
        assert!(!LockView::project(&state, &()).answerable);

        // dropped, though it is right
        answer(&running, "right");
        running.settled().await;
        let state = running.snapshot.borrow().value.as_ref().clone();
        assert_eq!(state.phase, LockPhase::Locked);
        assert!(!state.checking);
        assert_eq!(state.failures, 5);
        assert_eq!(running.methods.starts("password"), 5);
        assert_eq!(state.retry_end, Some(end), "a later state keeps the moment");
        running.shutdown().await;
    }
}

local! {
    async fn a_sleep_during_a_check_voids_it_kills_its_helper_and_counts_nothing() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let mut running = Setup::new()
            .bus(&bus)
            .typed("echo $$ > \"$D/pid\"\necho 'prompt hidden Password: '\nread p\nexec sleep 600")
            .start();
        running.until_available().await;
        logind.connected().await;
        locked(&mut running).await;
        answer(&running, "anything");
        until_true(|| !running.methods.recorded("pid").is_empty()).await;
        until(&mut running.snapshot, |state| state.checking).await;
        let pid: u32 = running.methods.recorded("pid").trim().parse().unwrap();
        assert!(!gone(pid));

        logind.prepare_for_sleep(true).await;
        let state = soon(&mut running, "the check was not voided", |state| !state.checking).await;
        assert_eq!(state.phase, LockPhase::Locked);
        assert_eq!(state.failure, None);
        assert_eq!(state.failures, 0, "a voided check counts for nothing");
        until_true(|| gone(pid)).await;

        // no answer is taken asleep, and one is taken after the wake-up
        answer(&running, "right");
        running.settled().await;
        assert_eq!(running.methods.starts("password"), 1);
        logind.prepare_for_sleep(false).await;
        // the key that woke the machine may have sent an empty field: dropped; a typed one isn't
        until_true(|| {
            answer(&running, "right");
            running.methods.starts("password") == 2
        })
        .await;
        running.shutdown().await;
    }
}

local! {
    async fn a_sleep_during_an_unlock_locks_again_and_holds_logind_until_it_is() {
        let bus = PrivateBus::start();
        let logind = FakeLogind::start(&bus).await;
        let setup = Setup::new().bus(&bus);
        let mut running = setup.start();
        running.until_available().await;
        logind.connected().await;
        locked(&mut running).await;
        running.platform.confirm_at_once(false);
        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;

        logind.prepare_for_sleep(true).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!logind.released_at(0), "not while the unlock is under way");
        running.platform.report(CompositorLock::Unlocked);
        soon(&mut running, "the session was not locked again", |state| {
            state.phase == LockPhase::Locking
        })
        .await;
        assert!(running.marker.exists(), "the lock is still owed");
        assert!(!logind.released_at(0), "not before it is locked");

        running.platform.report(CompositorLock::Locked);
        phase(&mut running, LockPhase::Locked).await;
        drew(&running);
        released(&logind, 0).await;
        running.shutdown().await;
    }
}

local! {
    async fn no_action_unlocks() {
        // every callback of the global and every internal action, whatever its arguments: a stack
        // that refuses everything leaves the session locked
        let mut running = Setup::new().typed(&format!("{ASK}exit 1")).start();
        running.until_available().await;
        locked(&mut running).await;

        let definition = Lock::definition();
        let mut actions: Vec<_> = definition.globals.iter().flat_map(|global| &global.actions).collect();
        actions.extend(&definition.internal);
        let names: Vec<_> = actions.iter().map(|action| action.name).collect();
        assert_eq!(names, ["lock", "answer"], "a new action needs this test");
        assert!(definition.internal.is_empty(), "no action only the runtime or IPC sends");
        for action in actions {
            for text in ["", "wrong", "right", "123456", "a\nb", &"x".repeat(5000)] {
                let arguments: Vec<Value> = action.arguments.iter().map(|_| Value::from(text)).collect();
                let sent = action.parse(&arguments, None).unwrap();
                running.mailbox.send(sent);
                running.settled().await;
                until(&mut running.snapshot, |state| !state.checking).await;
                assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked, "{} {text:?}", action.name);
            }
        }
        assert_eq!(running.platform.count("unlock"), 0);
        running.shutdown().await;
    }
}

local! {
    async fn a_passive_success_unlocks_while_the_typed_method_never_started() {
        let setup = Setup::new().passive("fingerprint", "sleep 1\nexit 0");
        let mut running = setup.start();
        running.until_available().await;
        // no window reads the methods: the lock screen shows a password field only
        locked(&mut running).await;
        let begin = Instant::now();
        let state = phase(&mut running, LockPhase::Unlocking).await;
        assert!(begin.elapsed() >= Duration::from_millis(900), "{:?}", begin.elapsed());
        assert_eq!(running.methods.starts("password"), 0);
        assert_eq!(state.failure, None);
        running.shutdown().await;
    }
}

local! {
    async fn passive_methods_run_while_the_session_is_locked_whether_or_not_a_window_reads_them() {
        let setup = Setup::new().passive("fingerprint", "echo 'info Place your finger'\nexec sleep 600");
        let mut running = setup.start();
        running.until_available().await;
        running.settled().await;
        assert_eq!(running.methods.starts("fingerprint"), 0, "not locked");
        locked(&mut running).await;
        let state = soon(&mut running, "the method said nothing", |state| {
            state.methods.first().is_some_and(|method| method.message.is_some())
        })
        .await;
        assert_eq!(state.methods[0].state, MethodState::Active);
        assert_eq!(
            state.methods[0].message.as_ref().map(|message| message.text.as_str()),
            Some("Place your finger")
        );
        until_true(|| running.methods.starts("fingerprint") == 1).await;
        // a window that reads them, and one that stops, change nothing
        windows(&running, true);
        windows(&running, false);
        running.settled().await;
        assert_eq!(running.methods.starts("fingerprint"), 1);
        assert_eq!(method_state_of(&running.snapshot.borrow(), "fingerprint"), Some(MethodState::Active));
        let pid = running.methods.pids("fingerprint")[0];
        // and the end of the lock ends the method
        running.platform.report(CompositorLock::Unlocked);
        phase(&mut running, LockPhase::Unlocked).await;
        until_true(|| gone(pid)).await;
        running.shutdown().await;
    }
}

fn method_state_of(state: &LockState, id: &str) -> Option<MethodState> {
    state
        .methods
        .iter()
        .find(|method| method.id == id)
        .map(|method| method.state)
}

local! {
    async fn a_typed_answer_unlocks_and_takes_the_passive_helper_with_it() {
        let setup = Setup::new().passive("fingerprint", "echo $$ > \"$D/pid\"\nexec sleep 600");
        let mut running = setup.start();
        running.until_available().await;
        locked(&mut running).await;
        windows(&running, true);
        until_true(|| !running.methods.recorded("pid").is_empty()).await;
        let pid: u32 = running.methods.recorded("pid").trim().parse().unwrap();

        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;
        until_true(|| gone(pid)).await;
        soon(&mut running, "the method is still shown as running", |state| {
            method_state_of(state, "fingerprint") != Some(MethodState::Active)
        })
        .await;
        running.shutdown().await;
    }
}

local! {
    async fn a_passive_refusal_pauses_activity_restarts_and_the_third_exhausts() {
        let setup = Setup::new()
            .passive("fingerprint", "echo 'error No match'\nexit 1")
            .timing(60_000, 100);
        let mut running = setup.start();
        running.until_available().await;
        locked(&mut running).await;
        windows(&running, true);
        let state = soon(&mut running, "no pause", |state| {
            method_state_of(state, "fingerprint") == Some(MethodState::Paused)
        })
        .await;
        assert_eq!(
            state.methods[0].message.as_ref().map(|message| message.kind),
            Some(MessageKind::Error),
            "the message stays while paused"
        );
        assert_eq!(running.methods.starts("fingerprint"), 1);
        running.settled().await;
        assert_eq!(running.methods.starts("fingerprint"), 1, "paused waits for activity");

        for round in 2..=3 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            running.platform.activity();
            until_true(|| running.methods.starts("fingerprint") == round).await;
        }
        soon(&mut running, "not exhausted", |state| {
            method_state_of(state, "fingerprint") == Some(MethodState::Exhausted)
        })
        .await;
        running.platform.activity();
        running.settled().await;
        assert_eq!(running.methods.starts("fingerprint"), 3);

        // the password still unlocks: passive refusals counted nowhere else
        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_reload_while_locked_keeps_the_password_path_and_the_passive_methods_running() {
        let setup = Setup::new().passive("fingerprint", "exec sleep 600");
        let mut running = setup.start();
        running.until_available().await;
        locked(&mut running).await;
        soon(&mut running, "the method never ran", |state| {
            method_state_of(state, "fingerprint") == Some(MethodState::Active)
        })
        .await;

        until_true(|| running.methods.starts("fingerprint") == 1).await;
        // the windows are torn down, and new ones are built
        windows(&running, true);
        windows(&running, false);
        running.settled().await;
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        assert_eq!(running.methods.starts("fingerprint"), 1);
        assert_eq!(
            method_state_of(&running.snapshot.borrow(), "fingerprint"),
            Some(MethodState::Active)
        );
        answer(&running, "right");
        phase(&mut running, LockPhase::Unlocking).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_locked_idle_lock_starts_nothing_and_wakes_nothing() {
        let setup = Setup::new().timing(300, 100);
        let mut running = setup.start();
        running.until_available().await;
        locked(&mut running).await;
        running.settled().await;
        let before = running.snapshot.borrow().clone();
        tokio::time::sleep(Duration::from_millis(1000)).await;
        // the deadline of a started conversation is the only one, and none was started
        assert_eq!(running.methods.starts("password"), 0);
        assert!(std::sync::Arc::ptr_eq(&before.value, &running.snapshot.borrow().value));
        running.shutdown().await;
    }
}

local! {
    async fn a_method_whose_service_is_missing_is_unavailable_and_never_started() {
        let setup = Setup::new().passive("fingerprint", "exit 0");
        fs::remove_file(setup.methods.path("pam.d").join("fingerprint")).unwrap();
        let mut running = setup.start();
        running.until_available().await;
        locked(&mut running).await;
        windows(&running, true);
        soon(&mut running, "no state for the method", |state| {
            method_state_of(state, "fingerprint") == Some(MethodState::Unavailable)
        })
        .await;
        running.settled().await;
        assert_eq!(running.methods.starts("fingerprint"), 0);
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        running.shutdown().await;
    }
}

local! {
    async fn a_run_that_ends_while_locked_leaves_the_lock_and_the_next_run_locks_again() {
        let mut running = Setup::new().start();
        running.until_available().await;
        locked(&mut running).await;
        assert!(running.marker.exists());
        let Fixture {
            running,
            platform,
            marker,
            _dir,
            ..
        } = running;
        running.shutdown().await;
        // nothing unlocked the compositor, and the marker is there for the next shell
        assert_eq!(platform.count("unlock"), 0);
        assert!(marker.exists());
    }
}

fn typed(text: &str) -> Answer {
    Answer { text: text.into() }
}

local! {
    async fn an_answer_is_busy_while_pam_checks_then_failed_wrong_secret_or_done() {
        let mut running = Setup::new().start();
        running.until_available().await;
        locked(&mut running).await;

        let wrong = running.call(typed("wr0ng-pass"));
        let value = running.attempt_ended(&wrong).await;
        assert_eq!(value.failure::<LockFailureReason>().map(|failure| failure.reason), Some(LockFailureReason::WrongSecret));
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        let shown = format!("{:?}", running.attempts);
        assert!(!shown.contains("wr0ng-pass"), "the table holds the answer: {shown}");

        let right = running.call(typed("right"));
        assert_eq!(running.attempt_ended(&right).await, AttemptValue::DONE);
        phase(&mut running, LockPhase::Unlocking).await;
        running.shutdown().await;
    }
}

local! {
    async fn a_check_that_cant_be_made_fails_the_answer_error_with_pams_words() {
        let mut running = Setup::new()
            .typed(&format!("{ASK}echo 'error The account is locked'\nkill -KILL $$"))
            .start();
        running.until_available().await;
        locked(&mut running).await;
        let key = running.call(typed("anything"));
        let value = running.attempt_ended(&key).await;
        assert_eq!(value.failure::<LockFailureReason>().map(|failure| failure.reason), Some(LockFailureReason::Error));
        assert_eq!(
            value.failed.map(|failed| failed.detail).as_deref(),
            Some("The account is locked")
        );
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        running.shutdown().await;
    }
}

local! {
    async fn an_answer_ends_done_at_a_later_question_and_the_next_one_is_its_own_attempt() {
        let mut running = Setup::new()
            .typed(
                "echo 'prompt hidden Password: '\nread p\n\
                 echo 'prompt visible Code: '\nread c\n\
                 [ \"$c\" = 123456 ] && exit 0\nexit 1",
            )
            .start();
        running.until_available().await;
        locked(&mut running).await;
        let first = running.call(typed("right"));
        assert_eq!(running.attempt_ended(&first).await, AttemptValue::DONE);
        assert!(running.snapshot.borrow().awaiting);
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Locked);
        let second = running.call(typed("123456"));
        assert_eq!(running.attempt_ended(&second).await, AttemptValue::DONE);
        phase(&mut running, LockPhase::Unlocking).await;
        running.shutdown().await;
    }
}

local! {
    async fn an_answer_the_lock_doesnt_take_fails_not_allowed_and_unlocks_nothing() {
        let mut running = Setup::new().start();
        running.until_available().await;
        // not locked
        let key = running.call(typed("right"));
        assert_eq!(running.attempt_ended(&key).await.failure::<LockFailureReason>().map(|failure| failure.reason), Some(LockFailureReason::NotAllowed));
        assert_eq!(running.methods.starts("password"), 0, "nothing was started");
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Unlocked);
        running.shutdown().await;
    }
}

local! {
    async fn an_answer_whose_run_ends_mid_check_fails_and_the_lock_stays() {
        let mut running = Setup::new()
            .typed("echo 'prompt hidden Password: '\nread p\nexec sleep 600")
            .start();
        running.until_available().await;
        locked(&mut running).await;
        let key = running.call(typed("right"));
        soon(&mut running, "not checking", |state| state.checking).await;
        assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
        let attempts = std::sync::Arc::clone(&running.attempts);
        let Fixture {
            running,
            platform,
            marker,
            _dir,
            ..
        } = running;
        running.shutdown().await;
        let value = attempts.read(&key);
        assert_eq!(value.failure::<LockFailureReason>().map(|failure| failure.reason), Some(LockFailureReason::Failed), "{value:?}");
        assert_eq!(platform.count("unlock"), 0, "nothing unlocked the compositor");
        assert!(marker.exists(), "the next run locks again");
    }
}

local! {
    async fn a_lock_is_busy_until_the_compositor_locks_and_failed_refused_when_it_wont() {
        let setup = Setup::new();
        setup.platform.confirm_at_once(false);
        let mut running = setup.start();
        running.until_available().await;
        let key = running.call(LockAction);
        phase(&mut running, LockPhase::Locking).await;
        assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
        running.platform.report(CompositorLock::Locked);
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);

        // locked already: done at once
        let again = running.call(LockAction);
        assert_eq!(running.attempt_ended(&again).await, AttemptValue::DONE);
        running.shutdown().await;

        let mut running = Setup::new().start();
        running.platform.refuse(Some("no lock window"));
        running.until_available().await;
        let key = running.call(LockAction);
        let value = running.attempt_ended(&key).await;
        assert_eq!(value.failure::<LockFailureReason>().map(|failure| failure.reason), Some(LockFailureReason::Refused));
        assert_eq!(running.snapshot.borrow().phase, LockPhase::Unlocked);
        running.shutdown().await;
    }
}
