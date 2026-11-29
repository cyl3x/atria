//! The polkit service on the actor runtime, against a fake polkitd on a private `dbus-daemon`, a
//! fake helper (a shell script that speaks polkit's helper protocol) and a fake UI platform that
//! reports the lock and when the dialog is presented: the registration, a wrong answer and the
//! right one, cancelling from both sides, a dialog that nobody shows, a caller that isn't polkitd,
//! polkitd restarting, and another agent holding the session. Nothing reaches PAM, the real system
//! bus, or polkit.
//!
//! Each test runs on a `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::collections::HashMap;
use std::fs;
use std::ops::{ControlFlow, Deref, DerefMut};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_core::actor::{Demand, DemandOf};
use atria_core::definition::{AttemptKey, AttemptValue};
use atria_core::ui::{LockScreen, LockState, Platform, Presented, Ui};
use atria_core::{Availability, UnavailableReason};
use atria_headless_fakes::logind::Logind;
use atria_headless_fakes::polkitd::{Polkitd, Request};
use atria_polkit::{
    Answer as AnswerAction, Backends, Cancel, Helper, Phase, Polkit, PolkitAgent, PolkitConfig,
    PolkitFailureReason, PolkitState, PromptKind, Secret, SelectIdentity, UserName,
};
use atria_test_support::{PrivateBus, until};
use tempfile::TempDir;
use tokio::task::{JoinHandle, LocalSet};
use tokio::time::{sleep, timeout};

const PATIENCE: Duration = Duration::from_secs(60);
const SESSION: &str = "c7";
const GRAPHICAL_SESSION: &str = "1";
const AGENT_PATH: &str = "/org/atria/PolicyKit1/AuthenticationAgent";
const AGENT: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
/// How long a test waits to see that something doesn't happen.
const QUIET: Duration = Duration::from_millis(400);
/// Longer than the second a dialog that never presents was once given.
const A_WHILE: Duration = Duration::from_millis(1500);
/// Longer than the five seconds a request nobody shows is given.
const GRACE_AND_MORE: Duration = Duration::from_secs(7);
const ROOT: &str = "unix-user:0";

/// The UI thread's platform as far as the service needs it: it holds the dialog's presentation
/// until the test presents it, and keeps the lock watches the service registers.
#[derive(Default)]
struct Screen {
    watches: Mutex<Vec<Watch>>,
    lock: Mutex<Option<LockState>>,
    waiting: Mutex<Vec<Done>>,
    /// What a window that shows the global is: `Presented` is held for the test to present, any
    /// other answer is given at once.
    answer: Mutex<Option<Presented>>,
}

type Watch = Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>;
type Done = Box<dyn FnOnce(Presented) + Send>;

impl Screen {
    fn ui(self: &Arc<Self>) -> Ui {
        let screen = Arc::clone(self);
        Ui::new(move |job| job(&*screen))
    }

    /// No window shows the global: the service is told so at once.
    fn nobody_shows(&self) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(Presented::NotShown);
    }

    fn lock(&self, state: LockState) {
        *self.lock.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
        let mut watches = self.watches.lock().unwrap_or_else(PoisonError::into_inner);
        watches.retain_mut(|watch| watch(state).is_continue());
    }

    /// Waits for the service to ask whether the dialog was presented.
    async fn asked(&self) {
        timeout(PATIENCE, async {
            while !self.waits() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the service never asked for the dialog's presentation");
    }

    /// Waits for the service to ask, and presents the dialog on an output.
    async fn present(&self) {
        self.asked().await;
        let waiting =
            std::mem::take(&mut *self.waiting.lock().unwrap_or_else(PoisonError::into_inner));
        for done in waiting {
            done(Presented::Presented);
        }
    }

    /// Whether the service waits for a presentation now.
    fn waits(&self) -> bool {
        !self
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }
}

impl Platform for Screen {
    fn lock_supported(&self) -> bool {
        true
    }
    fn lock_session(&self) -> Result<(), String> {
        Err("a fake".into())
    }
    fn unlock_session(&self) {}
    fn watch_lock(&self, mut report: Watch) {
        let state = (*self.lock.lock().unwrap_or_else(PoisonError::into_inner))
            .unwrap_or(LockState::Unlocked);
        if report(state).is_break() {
            return;
        }
        self.watches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(report);
    }
    fn watch_lock_screen(&self, _report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>) {}
    fn watch_lock_activity(&self, _report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {}
    fn watchdog_while_locked(&self) {}
    fn set_lock_window_kind(&self, _present: bool) {}
    fn request(&self, _line: &str) -> Result<(), String> {
        Ok(())
    }
    fn after_presented(&self, global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
        assert_eq!(global, "Polkit");
        let answer = *self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        match answer {
            Some(answer) => done(answer),
            None => self
                .waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(done),
        }
    }
    fn quit(&self) {}
    fn runtime_dir(&self) -> Option<PathBuf> {
        None
    }
}

/// The shared fake logind with this process in no session (a shell run as a systemd user
/// service): `GetSessionByPID` fails as logind's does and `GetSession("auto")` names the user's
/// graphical one.
async fn start_logind_outside_every_session(bus: &PrivateBus) -> Logind {
    let (logind, _lines) = Logind::start(&bus.address, Logind::permissive())
        .await
        .unwrap();
    logind.set_outside().await;
    logind
}

/// What the agent answered a `BeginAuthentication`.
type Answer = Result<(), zbus::Error>;

/// polkitd asks the registered agent to authenticate `identity` (`unix-user:UID` or
/// `unix-group:GID`).
async fn begin(polkitd: &Polkitd, cookie: &str, identity: &str) -> JoinHandle<Answer> {
    begin_with(
        polkitd,
        cookie,
        identity,
        "Authentication is needed to do it",
        vec![("program".to_owned(), "/bin/true".to_owned())],
    )
    .await
}

/// [`begin`] with the message and details polkitd sends.
async fn begin_with(
    polkitd: &Polkitd,
    cookie: &str,
    identity: &str,
    message: &str,
    details: Vec<(String, String)>,
) -> JoinHandle<Answer> {
    let request = Request {
        action: Some("org.example.act".into()),
        message: Some(message.into()),
        icon: Some("dialog-password".into()),
        details,
        identities: vec![identity.into()],
        cookie: Some(cookie.into()),
        ..Request::default()
    };
    polkitd.begin(request).await.unwrap().1
}

/// A helper that asks for a password, takes `right`, and refuses anything else, and writes the
/// user and cookie it was given to `log`.
fn fake_helper(dir: &Path, log: &Path) -> PathBuf {
    let script = dir.join("polkit-agent-helper-1");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             read cookie\n\
             printf '%s %s\\n' \"$1\" \"$cookie\" >> '{}'\n\
             echo 'PAM_TEXT_INFO Touch\\040your key'\n\
             echo 'PAM_PROMPT_ECHO_OFF Password: '\n\
             read answer\n\
             if [ \"$answer\" = right ]; then echo SUCCESS; else\n\
               echo 'PAM_ERROR_MSG Authentication failure'; echo FAILURE; fi\n",
            log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// The running service, the UI thread's platform it talks to, and the helper's log with the
/// directory that holds it.
struct Started {
    running: atria_test_support::Running<Polkit>,
    screen: Arc<Screen>,
    helper_log: PathBuf,
    _dir: TempDir,
}

impl Started {
    async fn shutdown(self) {
        self.running.shutdown().await;
    }
}

impl Deref for Started {
    type Target = atria_test_support::Running<Polkit>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl DerefMut for Started {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

type Running = Started;

fn start(bus: &PrivateBus, helper: Option<PathBuf>) -> Running {
    start_for(bus, helper, Some(SESSION.to_owned()))
}

/// Starts the service; with no `session` it asks logind for this process's.
fn start_for(bus: &PrivateBus, helper: Option<PathBuf>, session: Option<String>) -> Running {
    let dir = TempDir::new().unwrap();
    let helper_log = dir.path().join("helper.log");
    let helper = helper.unwrap_or_else(|| fake_helper(dir.path(), &helper_log));
    let screen = Arc::new(Screen::default());
    let config = PolkitConfig::new(
        Backends {
            system_bus: bus.address.clone(),
            session,
            helper: Helper::Program(helper),
        },
        screen.ui(),
    );
    Started {
        running: atria_test_support::Running::start(config),
        screen,
        helper_log,
        _dir: dir,
    }
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// What the windows do: place the agent in a `Logic` window.
fn placed() -> DemandOf<Polkit> {
    Demand::default().place(PolkitAgent)
}

/// Waits until the agent is registered with polkitd.
async fn registered(polkitd: &Polkitd) {
    timeout(PATIENCE, async {
        while polkitd.registration().is_none() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the agent never registered");
}

/// Waits until a request is shown, then presents its dialog, and then until the helper asks.
async fn asking(running: &mut Running) -> PolkitState {
    until(&mut running.snapshot, |state| state.request.is_some()).await;
    running.screen.present().await;
    until(&mut running.snapshot, |state| {
        state
            .request
            .as_ref()
            .is_some_and(|request| matches!(request.phase, Phase::Prompt(_)))
    })
    .await
    .value
    .as_ref()
    .clone()
}

/// The state shown now.
fn shown(running: &Running) -> PolkitState {
    running.snapshot.borrow().value.as_ref().clone()
}

/// The id of the request shown now.
fn current(running: &Running) -> u64 {
    shown(running).request.map_or(0, |request| request.id)
}

async fn idle(running: &mut Running) {
    until(&mut running.snapshot, |state| state.request.is_none()).await;
}

fn answer(running: &Running, text: &str) {
    running.mailbox.act(AnswerAction {
        request_id: current(running).to_string(),
        text: Secret::from(text),
    });
}

fn helper_log(running: &Running) -> String {
    fs::read_to_string(&running.helper_log).unwrap_or_default()
}

/// Waits for the answer of a `BeginAuthentication` and returns the error's D-Bus name.
async fn error_name(call: JoinHandle<Answer>) -> String {
    match timeout(PATIENCE, call).await.unwrap().unwrap() {
        Err(zbus::Error::MethodError(name, _, _)) => name.to_string(),
        other => panic!("not an error reply: {other:?}"),
    }
}

/// A fake polkitd, and the service with the agent placed and registered.
async fn started(bus: &PrivateBus) -> (Polkitd, Running) {
    let polkitd = Polkitd::start(&bus.address).await.unwrap();
    let mut running = start(bus, None);
    running.until_available().await;
    running.mailbox.demand(placed());
    registered(&polkitd).await;
    (polkitd, running)
}

#[tokio::test]
async fn the_agent_registers_for_the_session_with_its_object() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, running) = started(&bus).await;
        let registration = polkitd.registration().expect("registered");
        assert_eq!(registration.session, SESSION);
        assert_eq!(registration.path, AGENT_PATH);
        assert_ne!(registration.locale, "");
        assert_eq!(shown(&running), PolkitState::default());
        running.shutdown().await;
        assert_eq!(polkitd.unregistered(), 1, "taken back at the end");
    })
    .await;
}

#[tokio::test]
async fn the_agent_is_registered_only_while_a_window_places_it() {
    local(async {
        let bus = PrivateBus::start();
        let polkitd = Polkitd::start(&bus.address).await.unwrap();
        let mut running = start(&bus, None);
        running.until_available().await;
        running.settled().await;
        assert!(polkitd.registration().is_none(), "nothing places the agent");

        running.mailbox.demand(placed());
        registered(&polkitd).await;
        running.mailbox.demand(Demand::default());
        timeout(PATIENCE, async {
            while polkitd.registration().is_some() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the agent stayed registered");
        assert_eq!(polkitd.unregistered(), 1);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_shell_outside_every_session_registers_for_the_users_graphical_one() {
    local(async {
        let bus = PrivateBus::start();
        let _logind = start_logind_outside_every_session(&bus).await;
        let polkitd = Polkitd::start(&bus.address).await.unwrap();
        let mut running = start_for(&bus, None, None);
        running.until_available().await;
        running.mailbox.demand(placed());
        registered(&polkitd).await;
        assert_eq!(
            polkitd.registration().expect("registered").session,
            GRAPHICAL_SESSION
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_texts_of_a_request_arrive_without_control_and_bidi_characters() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        // what pkexec sends: the command line of any program the user can start
        let call = begin_with(
            &polkitd,
            "cookie-1",
            ROOT,
            "Run as root\u{202e}gpj.exe\u{7}\nsecond line",
            vec![("program\u{202e}".into(), "/bin/\u{202e}evil\nrm -rf".into())],
        )
        .await;

        let shown = until(&mut running.snapshot, |state| state.request.is_some()).await;
        let request = shown.request.clone().unwrap();
        assert_eq!(request.message, "Run as rootgpj.exe\nsecond line");
        assert_eq!(request.details[0].key, "program");
        assert_eq!(request.details[0].value, "/bin/evil\nrm -rf");
        drop(call);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_wrong_answer_is_asked_again_and_the_right_one_authenticates() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;

        let state = asking(&mut running).await;
        let request = state.request.unwrap();
        assert_eq!(request.action_id, "org.example.act");
        assert_eq!(request.message, "Authentication is needed to do it");
        assert_eq!(request.icon, "dialog-password");
        assert_eq!(request.details[0].key, "program");
        assert_eq!(request.identity, UserName("root".into()));
        assert_eq!(
            request
                .notices
                .iter()
                .map(|notice| notice.text.as_str())
                .collect::<Vec<_>>(),
            ["Touch your key"],
            "the helper's escapes are undone"
        );
        let Phase::Prompt(prompt) = request.phase else {
            panic!("{request:?}")
        };
        assert_eq!(
            (prompt.kind, prompt.text.as_str()),
            (PromptKind::Secret, "Password:")
        );

        answer(&running, "wrong");
        // the new helper's dialog is on screen already
        let state = until(&mut running.snapshot, |state| {
            state.request.as_ref().is_some_and(|request| {
                request.failures == 1 && matches!(request.phase, Phase::Prompt(_))
            })
        })
        .await;
        assert_eq!(
            state.request.clone().unwrap().error,
            "Authentication failure",
            "what PAM said about the refusal stays until the next answer"
        );
        assert!(
            !call.is_finished(),
            "polkitd waits while the user may try again"
        );

        answer(&running, "right");
        idle(&mut running).await;
        timeout(PATIENCE, call).await.unwrap().unwrap().unwrap();
        let log = helper_log(&running);
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            ["root cookie-1", "root cookie-1"],
            "one helper per attempt, the cookie on its input"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_user_cancelling_refuses_polkitd() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        running.mailbox.act(Cancel {
            request_id: current(&running).to_string(),
        });
        idle(&mut running).await;
        assert_eq!(
            error_name(call).await,
            "org.freedesktop.PolicyKit1.Error.Cancelled"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn polkitd_cancelling_ends_the_request_and_the_next_one_goes_on() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let first = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        let second = begin(&polkitd, "cookie-2", ROOT).await;
        let state = until(&mut running.snapshot, |state| state.queued == 1).await;
        assert!(state.request.is_some());

        polkitd.cancel("cookie-1").await.unwrap();
        assert_eq!(
            error_name(first).await,
            "org.freedesktop.PolicyKit1.Error.Cancelled"
        );
        // the second one's dialog is seen, then its helper asks
        until(&mut running.snapshot, |state| {
            state.queued == 0 && state.request.is_some()
        })
        .await;
        asking(&mut running).await;
        answer(&running, "right");
        timeout(PATIENCE, second).await.unwrap().unwrap().unwrap();
        assert!(helper_log(&running).contains("root cookie-2"));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_no_window_shows_is_cancelled() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        running.screen.nobody_shows();
        // no window shows the global: the grace period runs out, and no helper ran meanwhile
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        assert_eq!(
            error_name(call).await,
            "org.freedesktop.PolicyKit1.Error.Cancelled"
        );
        idle(&mut running).await;
        assert_eq!(
            helper_log(&running),
            "",
            "a helper ran for a request nobody shows"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn what_the_windows_place_outlives_a_lost_bus_connection() {
    local(async {
        let mut bus = PrivateBus::start();
        let (_polkitd, mut running) = started(&bus).await;

        bus.stop();
        running.until_unavailable().await;
        bus.restart();
        let polkitd = Polkitd::start(&bus.address).await.unwrap();
        running.until_available().await;

        // an agent that wasn't registered again would get no request, and no prompt would show
        registered(&polkitd).await;
        let _call = begin(&polkitd, "cookie-1", ROOT).await;
        let state = asking(&mut running).await;
        assert!(state.request.is_some());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_made_while_locked_starts_no_helper_until_the_unlock() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        running.screen.lock(LockState::Locked);
        running.settled().await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        sleep(QUIET).await;
        assert_eq!(helper_log(&running), "", "a helper ran behind the lock");
        assert!(shown(&running).request.is_none(), "a dialog to show");
        assert!(!running.screen.waits(), "a dialog nobody could see");

        running.screen.lock(LockState::Unlocked);
        asking(&mut running).await;
        assert!(helper_log(&running).contains("root cookie-1"));
        answer(&running, "right");
        timeout(PATIENCE, call).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_waiting_for_the_unlock_outlasts_the_grace_period() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, running) = started(&bus).await;
        // no window shows the global, and the session is locked for longer than the grace
        running.screen.nobody_shows();
        running.screen.lock(LockState::Locking);
        running.settled().await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        assert!(
            timeout(GRACE_AND_MORE, call).await.is_err(),
            "the request was answered while locked"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lock_stops_the_helper_and_the_request_asks_again_after_the_unlock() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;

        running.screen.lock(LockState::Locking);
        idle(&mut running).await;
        // what is typed into the lock isn't an answer
        running.mailbox.act(AnswerAction {
            request_id: "1".into(),
            text: Secret::from("right"),
        });
        sleep(QUIET).await;
        assert!(!call.is_finished(), "an answer reached the request");
        assert_eq!(helper_log(&running).lines().count(), 1);

        running.screen.lock(LockState::Unlocked);
        asking(&mut running).await;
        assert_eq!(helper_log(&running).lines().count(), 2, "a new helper");
        answer(&running, "right");
        timeout(PATIENCE, call).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_dialog_presented_after_the_lock_began_starts_no_helper() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        running.screen.asked().await;

        // the dialog is presented as the lock begins: nobody saw the request
        running.screen.lock(LockState::Locking);
        idle(&mut running).await;
        running.screen.present().await;
        sleep(QUIET).await;
        assert_eq!(helper_log(&running), "", "a helper ran behind the lock");

        running.screen.lock(LockState::Unlocked);
        asking(&mut running).await;
        answer(&running, "right");
        timeout(PATIENCE, call).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_helper_starts_only_once_the_dialog_was_presented() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let first = begin(&polkitd, "cookie-1", ROOT).await;
        let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
        assert_eq!(state.request.clone().unwrap().phase, Phase::Starting);
        // no timer starts PAM: the dialog is out of sight
        sleep(A_WHILE).await;
        assert_eq!(
            helper_log(&running),
            "",
            "PAM started before the dialog was seen"
        );

        asking(&mut running).await;
        assert_eq!(helper_log(&running).lines().count(), 1);
        answer(&running, "right");
        timeout(PATIENCE, first).await.unwrap().unwrap().unwrap();

        // the next request's dialog is waited for as well
        let second = begin(&polkitd, "cookie-2", ROOT).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        sleep(A_WHILE).await;
        assert_eq!(
            helper_log(&running).lines().count(),
            1,
            "PAM started unseen"
        );
        asking(&mut running).await;
        answer(&running, "right");
        timeout(PATIENCE, second).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answer_typed_for_a_replaced_request_does_not_reach_the_next_one() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let first = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        let typed_for = current(&running);
        let second = begin(&polkitd, "cookie-2", ROOT).await;
        until(&mut running.snapshot, |state| state.queued == 1).await;

        // polkitd cancels the request the user is typing for; the next one is shown in its place
        polkitd.cancel("cookie-1").await.unwrap();
        drop(first);
        until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.id != typed_for)
        })
        .await;
        asking(&mut running).await;

        // the right password, for the request that is gone: PAM would accept it
        running.mailbox.act(AnswerAction {
            request_id: typed_for.to_string(),
            text: Secret::from("right"),
        });
        running.mailbox.act(Cancel {
            request_id: typed_for.to_string(),
        });
        sleep(QUIET).await;
        assert!(!second.is_finished(), "the answer reached the next request");
        assert!(
            matches!(
                shown(&running).request.map(|request| request.phase),
                Some(Phase::Prompt(_))
            ),
            "the next request still asks"
        );

        answer(&running, "right");
        timeout(PATIENCE, second).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_whose_agent_is_no_longer_placed_is_cancelled_too() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        running.mailbox.demand(Demand::default());
        assert_eq!(
            error_name(call).await,
            "org.freedesktop.PolicyKit1.Error.Cancelled"
        );
        assert_eq!(polkitd.unregistered(), 1);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn only_polkitd_may_call_the_agent() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let intruder = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        let agent = polkitd.registration().unwrap().sender;
        let forged_begin = intruder
            .call_method(
                Some(agent.as_str()),
                AGENT_PATH,
                Some(AGENT),
                "BeginAuthentication",
                &(
                    "org.example.act",
                    "Your password, please",
                    "",
                    HashMap::<&str, &str>::new(),
                    "forged",
                    vec![(
                        "unix-user",
                        HashMap::from([("uid", zbus::Variant::from(0_u32))]),
                    )],
                ),
            )
            .await;
        assert!(forged_begin.is_err(), "{forged_begin:?}");
        // a forged cancel doesn't end the real request either
        let real = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        let cancel = intruder
            .call_method(
                Some(agent.as_str()),
                AGENT_PATH,
                Some(AGENT),
                "CancelAuthentication",
                &("cookie-1",),
            )
            .await;
        assert!(cancel.is_err(), "{cancel:?}");
        assert!(shown(&running).request.is_some());
        assert!(!real.is_finished());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_nobody_can_authenticate_fails() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, running) = started(&bus).await;
        // no user has this uid
        let call = begin(&polkitd, "cookie-1", "unix-user:4000000000").await;
        assert_eq!(
            error_name(call).await,
            "org.freedesktop.PolicyKit1.Error.Failed"
        );
        assert_eq!(shown(&running).request, None);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_shells_own_user_is_chosen_first_where_the_request_offers_it() {
    local(async {
        let uid = nix::unistd::getuid();
        let Ok(Some(own)) = nix::unistd::User::from_uid(uid) else {
            // a user the name service doesn't know is offered to no one
            return;
        };
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let request = Request {
            identities: vec![ROOT.into(), format!("unix-user:{uid}")],
            cookie: Some("cookie-1".into()),
            ..Request::default()
        };
        let _call = polkitd.begin(request).await.unwrap();
        let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
        assert_eq!(state.request.clone().unwrap().identity, UserName(own.name));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn choosing_another_identity_starts_the_helper_for_that_user() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let request = Request {
            identities: vec![ROOT.into(), "unix-user:65534".into()],
            cookie: Some("cookie-1".into()),
            ..Request::default()
        };
        let _call = polkitd.begin(request).await.unwrap();
        let state = asking(&mut running).await;
        let request = state.request.unwrap();
        if request.identities.len() < 2 {
            // the name service doesn't know the second user
            return;
        }
        let other = request
            .identities
            .iter()
            .find(|identity| identity.name != request.identity)
            .unwrap()
            .name
            .clone();
        running.mailbox.act(SelectIdentity {
            request_id: request.id.to_string(),
            identity_id: other.0.clone(),
        });
        until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.identity == other)
        })
        .await;
        timeout(PATIENCE, async {
            while !helper_log(&running).contains(&format!("{} cookie-1", other.0)) {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the helper never started for the other user");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_cancel_that_outran_its_call_cancels_the_call_when_it_comes() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, running) = started(&bus).await;
        polkitd.cancel("cookie-1").await.unwrap();
        running.settled().await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        assert_eq!(
            error_name(call).await,
            "org.freedesktop.PolicyKit1.Error.Cancelled"
        );
        assert_eq!(
            shown(&running).request,
            None,
            "a dialog for a withdrawn request"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn polkitd_restarting_ends_the_requests_and_registers_the_agent_again() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;

        polkitd.stop().await;
        idle(&mut running).await;
        // the call polkitd made ends with its connection
        assert!(timeout(PATIENCE, call).await.is_ok());

        let restarted = Polkitd::start(&bus.address).await.unwrap();
        registered(&restarted).await;
        let registration = restarted.registration().unwrap();
        assert_eq!(registration.session, SESSION);
        assert_eq!(registration.path, AGENT_PATH);
        // the new polkitd is the one let in
        let second = begin(&restarted, "cookie-2", ROOT).await;
        asking(&mut running).await;
        answer(&running, "right");
        timeout(PATIENCE, second).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn another_agent_for_the_session_makes_the_service_unavailable_as_in_use() {
    local(async {
        let bus = PrivateBus::start();
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        // another agent, on a connection that stays, holds the session
        let other = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .unwrap();
        other
            .call_method(
                Some("org.freedesktop.PolicyKit1"),
                "/org/freedesktop/PolicyKit1/Authority",
                Some("org.freedesktop.PolicyKit1.Authority"),
                "RegisterAuthenticationAgent",
                &(
                    (
                        "unix-session",
                        HashMap::from([("session-id", zbus::Variant::from(SESSION))]),
                    ),
                    "en_US.UTF-8",
                    zbus::ObjectPath::try_from("/org/example/Agent").unwrap(),
                ),
            )
            .await
            .unwrap();
        let mut running = start(&bus, None);
        running.until_available().await;
        running.mailbox.demand(placed());
        let availability = until(&mut running.availability, |availability| {
            matches!(availability, Availability::Unavailable { .. })
        })
        .await;
        let Availability::Unavailable { reason, .. } = availability else {
            panic!("{availability:?}")
        };
        assert_eq!(reason, UnavailableReason::InUse);
        assert_eq!(reason.as_str(), "in use");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn without_a_helper_the_service_is_unavailable() {
    local(async {
        let bus = PrivateBus::start();
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        let mut running = start(
            &bus,
            Some(PathBuf::from("/nonexistent/polkit-agent-helper-1")),
        );
        let availability = until(&mut running.availability, |availability| {
            matches!(availability, Availability::Unavailable { .. })
        })
        .await;
        let Availability::Unavailable { reason, detail } = availability else {
            panic!("{availability:?}")
        };
        assert_eq!(reason, UnavailableReason::NotRunning);
        assert!(detail.contains("no polkit agent helper"), "{detail}");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_helper_that_appears_later_makes_the_service_available() {
    local(async {
        let bus = PrivateBus::start();
        let _polkitd = Polkitd::start(&bus.address).await.unwrap();
        let _logind = start_logind_outside_every_session(&bus).await;
        let elsewhere = TempDir::new().unwrap();
        let directory = elsewhere.path().join("libexec");
        let mut running = start(&bus, Some(directory.join("polkit-agent-helper-1")));
        until(&mut running.availability, |availability| {
            matches!(availability, Availability::Unavailable { .. })
        })
        .await;
        // the runtime starts its wait for the backend after publishing the state
        sleep(Duration::from_millis(300)).await;
        fs::create_dir(&directory).unwrap();
        fake_helper(&directory, &elsewhere.path().join("helper.log"));
        // watching the directory, not polling
        timeout(Duration::from_secs(2), running.until_available())
            .await
            .expect("the helper appeared, and the service didn't notice at once");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_lost_bus_connection_ends_the_run_and_it_is_retried() {
    local(async {
        let mut bus = PrivateBus::start();
        let (_polkitd, mut running) = started(&bus).await;

        bus.stop();
        let availability = timeout(Duration::from_secs(5), running.until_unavailable())
            .await
            .expect("the run went on without its connection");
        let Availability::Unavailable { reason, .. } = availability else {
            panic!("{availability:?}")
        };
        // a lost connection is the kind of error atria-dbus has the runtime retry
        assert_eq!(reason, UnavailableReason::Restarting);
        running.shutdown().await;
    })
    .await;
}

#[test]
fn a_window_that_places_the_agent_is_the_services_demand() {
    use atria_core::definition::{Demanded, Service as _};

    let definition = Polkit::definition();
    let mut demanded = Demanded::default();
    demanded.call("Polkit", "activity-polkit-agent", Vec::new(), 1.0);
    let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
    assert!(demand.placed::<PolkitAgent>().is_some());
    assert_eq!(
        definition.demand(&Demanded::default(), &mut |_| {}),
        Demand::default()
    );
}

/// Calls the answer action as a window does, and returns its attempt.
fn tried(running: &Running, request_id: &str, text: &str) -> AttemptKey {
    running.call(AnswerAction {
        request_id: request_id.to_owned(),
        text: Secret::from(text),
    })
}

#[tokio::test]
async fn an_answer_is_failed_wrong_secret_when_refused_and_done_when_it_authenticates() {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        let id = current(&running).to_string();

        let wrong = tried(&running, &id, "wr0ng-pass");
        let value = running.attempt_ended(&wrong).await;
        assert_eq!(
            value
                .failure::<PolkitFailureReason>()
                .map(|failure| failure.reason),
            Some(PolkitFailureReason::WrongSecret)
        );
        let shown = format!("{:?}", running.attempts);
        assert!(
            !shown.contains("wr0ng-pass"),
            "the table holds the answer: {shown}"
        );
        // the request goes on, asking again, and counts the refusal
        until(&mut running.snapshot, |state| {
            state.request.as_ref().is_some_and(|request| {
                request.failures == 1 && matches!(request.phase, Phase::Prompt(_))
            })
        })
        .await;

        let right = tried(&running, &id, "right");
        assert_eq!(running.attempt_ended(&right).await, AttemptValue::DONE);
        idle(&mut running).await;
        timeout(PATIENCE, call).await.unwrap().unwrap().unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answer_for_another_request_or_without_a_question_or_over_long_fails_and_reaches_nothing()
 {
    local(async {
        let bus = PrivateBus::start();
        let (polkitd, mut running) = started(&bus).await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        let id = current(&running).to_string();

        let other = tried(&running, "9999", "right");
        assert_eq!(
            running
                .attempt_ended(&other)
                .await
                .failure::<PolkitFailureReason>()
                .map(|failure| failure.reason),
            Some(PolkitFailureReason::NotFound)
        );
        let long = tried(&running, &id, &"x".repeat(600));
        assert_eq!(
            running
                .attempt_ended(&long)
                .await
                .failure::<PolkitFailureReason>()
                .map(|failure| failure.reason),
            Some(PolkitFailureReason::Invalid)
        );
        let lines = tried(&running, &id, "a\nb");
        assert_eq!(
            running
                .attempt_ended(&lines)
                .await
                .failure::<PolkitFailureReason>()
                .map(|failure| failure.reason),
            Some(PolkitFailureReason::Invalid)
        );
        // nothing reached the helper: the request still waits at its question
        assert!(matches!(
            running
                .snapshot
                .borrow()
                .request
                .as_ref()
                .map(|request| &request.phase),
            Some(Phase::Prompt(_))
        ));
        assert!(!call.is_finished());
        drop(call);
        running.shutdown().await;
    })
    .await;
}

/// A helper that asks for a password and then does `after`.
fn helper_that(dir: &Path, after: &str) -> PathBuf {
    let script = dir.join("slow-helper");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nread cookie\necho 'PAM_PROMPT_ECHO_OFF Password: '\nread answer\n{after}\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// Starts the service with a helper of the test's own, as `started` does.
async fn started_with(bus: &PrivateBus, dir: &TempDir, after: &str) -> (Polkitd, Running) {
    let polkitd = Polkitd::start(&bus.address).await.unwrap();
    let mut running = start(bus, Some(helper_that(dir.path(), after)));
    running.until_available().await;
    running.mailbox.demand(placed());
    registered(&polkitd).await;
    (polkitd, running)
}

#[tokio::test]
async fn an_answer_is_busy_until_the_request_ends_and_then_fails_not_found() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (polkitd, mut running) = started_with(&bus, &dir, "exec sleep 600").await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        let id = current(&running).to_string();

        let key = tried(&running, &id, "right");
        until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.phase == Phase::Checking)
        })
        .await;
        assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
        running.mailbox.act(Cancel { request_id: id });
        assert_eq!(
            running
                .attempt_ended(&key)
                .await
                .failure::<PolkitFailureReason>()
                .map(|failure| failure.reason),
            Some(PolkitFailureReason::NotFound)
        );
        drop(call);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answer_fails_as_moved_on_when_another_identity_is_chosen_while_it_is_checked() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let polkitd = Polkitd::start(&bus.address).await.unwrap();
        let mut running = start(&bus, Some(helper_that(dir.path(), "exec sleep 600")));
        running.until_available().await;
        running.mailbox.demand(placed());
        registered(&polkitd).await;
        let request = Request {
            identities: vec![ROOT.into(), "unix-user:65534".into()],
            cookie: Some("cookie-1".into()),
            ..Request::default()
        };
        let _call = polkitd.begin(request).await.unwrap();
        let request = asking(&mut running).await.request.unwrap();
        let Some(other) = request
            .identities
            .iter()
            .find(|identity| identity.name != request.identity)
            .map(|identity| identity.name.clone())
        else {
            // the name service doesn't know the second user
            return;
        };

        let key = tried(&running, &request.id.to_string(), "right");
        until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.phase == Phase::Checking)
        })
        .await;
        running.mailbox.act(SelectIdentity {
            request_id: request.id.to_string(),
            identity_id: other.0,
        });
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<PolkitFailureReason>()
                .map(|failure| failure.reason),
            Some(PolkitFailureReason::Failed),
            "{value:?}"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_helper_that_ends_without_a_verdict_fails_the_answer_ended_and_the_request_waits() {
    local(async {
        let bus = PrivateBus::start();
        let dir = TempDir::new().unwrap();
        let (polkitd, mut running) = started_with(&bus, &dir, "exit 0").await;
        let call = begin(&polkitd, "cookie-1", ROOT).await;
        asking(&mut running).await;
        let id = current(&running).to_string();

        let key = tried(&running, &id, "right");
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<PolkitFailureReason>()
                .map(|failure| failure.reason),
            Some(PolkitFailureReason::Ended),
            "{value:?}"
        );
        let state = shown(&running);
        let request = state
            .request
            .expect("the request stays for the user to end");
        assert_eq!(request.phase, Phase::Failed);
        assert!(
            request.notices.last().is_some_and(|notice| notice.error),
            "what the helper reported is a notice: {request:?}"
        );
        assert!(!call.is_finished(), "polkitd waits for the user to cancel");
        drop(call);
        running.shutdown().await;
    })
    .await;
}
