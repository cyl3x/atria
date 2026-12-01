//! The pinentry service on the actor runtime, against a client of the test's own on a socket in a
//! temporary directory and a fake Secret Service on a private bus: the handshake, every answer, a
//! second field that differs, the quality round trip, a program that leaves, queued requests, a
//! request nobody shows, and what is looked up, deleted and stored in the Secret Service. Nothing
//! reaches the user's session bus or gpg-agent.
//!
//! Each test runs on a `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::collections::HashMap;
use std::ops::{ControlFlow, Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use atria_core::actor::{Demand, DemandOf};
use atria_core::definition::{AttemptKey, AttemptStatus, AttemptValue};
use atria_core::ui::{LockScreen, LockState, Platform, Presented, Ui};
use atria_pinentry::{
    Answer, Ask, Backends, Cancel, CheckQuality, Confirm, Mode, Pinentry, PinentryAgent,
    PinentryConfig, PinentryFailureReason, Reply, Secret, StopTimeout, ToProgram, ToShell,
};
use atria_test_support::{PrivateBus, until};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::task::LocalSet;
use tokio::time::{sleep, timeout};

const PATIENCE: Duration = Duration::from_secs(20);
const KEYGRIP: &str = "n/1234567890ABCDEF1234567890ABCDEF12345678";
const STORED: &str = "stored-in-the-vault-4711";

type Watch = Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>;

/// The UI thread's platform as far as the service needs it: it keeps the lock watches the service
/// registers, and the test reports the lock to them.
#[derive(Default)]
struct Screen {
    watches: Mutex<Vec<Watch>>,
    lock: Mutex<Option<LockState>>,
}

impl Screen {
    fn ui(self: &Arc<Self>) -> Ui {
        let screen = Arc::clone(self);
        Ui::new(move |job| job(&*screen))
    }

    fn lock(&self, state: LockState) {
        *self.lock.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
        let mut watches = self.watches.lock().unwrap_or_else(PoisonError::into_inner);
        watches.retain_mut(|watch| watch(state).is_continue());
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
    fn after_presented(&self, _global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
        done(Presented::NotShown);
    }
    fn quit(&self) {}
    fn runtime_dir(&self) -> Option<PathBuf> {
        None
    }
}

/// The running service, with the socket a program connects to, the platform it talks to, and the
/// directory that holds the socket.
struct Started {
    running: atria_test_support::Running<Pinentry>,
    screen: Arc<Screen>,
    socket: PathBuf,
    _dir: TempDir,
}

impl Started {
    async fn shutdown(self) {
        self.running.shutdown().await;
    }
}

impl Deref for Started {
    type Target = atria_test_support::Running<Pinentry>;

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

/// What the windows do: place the agent in a `Logic` window.
fn placed() -> DemandOf<Pinentry> {
    Demand::default().place(PinentryAgent)
}

/// The service with no window placing the agent yet.
async fn start_idle(session_bus: Option<String>) -> Running {
    log();
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("pinentry.sock");
    let screen = Arc::new(Screen::default());
    let config = PinentryConfig::new(
        Backends {
            socket: socket.clone(),
            session_bus,
        },
        screen.ui(),
    );
    let mut running = Started {
        running: atria_test_support::Running::start(config),
        screen,
        socket,
        _dir: dir,
    };
    running.until_available().await;
    running
}

/// Waits until `socket` is there.
async fn listening(socket: &Path) {
    timeout(PATIENCE, async {
        while !socket.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the service never listened");
}

/// The service with the agent placed, listening, and `session_bus` its session bus.
async fn start_with(session_bus: Option<String>) -> Running {
    let running = start_idle(session_bus).await;
    running.mailbox.demand(placed());
    listening(&running.socket).await;
    running
}

async fn start() -> Running {
    start_with(None).await
}

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

async fn connect(running: &Running) -> Program {
    let (read, write) = UnixStream::connect(&running.socket)
        .await
        .unwrap()
        .into_split();
    Program {
        read: BufReader::new(read),
        write,
    }
}

struct Program {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
}

impl Program {
    async fn send(&mut self, message: &ToShell) {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        self.write.write_all(&line).await.unwrap();
    }

    async fn receive(&mut self) -> ToProgram {
        let mut line = String::new();
        timeout(PATIENCE, self.read.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}: {line:?}"))
    }

    async fn hello(&mut self) {
        self.send(&ToShell::Hello).await;
        assert_eq!(self.receive().await, ToProgram::Welcome);
    }
}

fn pin_ask() -> Ask {
    Ask {
        mode: Some(Mode::Pin),
        description: "Unlock the key".into(),
        prompt: "Passphrase:".into(),
        error: "Bad Passphrase".into(),
        ..Ask::default()
    }
}

fn secret(text: &str) -> Secret {
    Secret::from(text)
}

/// The state shown now.
fn shown_state(running: &Running) -> atria_pinentry::PinentryState {
    running.snapshot.borrow().value.as_ref().clone()
}

/// The id of the request shown now.
fn current(running: &Running) -> u64 {
    shown_state(running).request.map_or(0, |request| request.id)
}

fn confirm(running: &Running, request: u64, ok: bool) {
    running.mailbox.act(Confirm {
        request_id: request.to_string(),
        ok,
    });
}

fn cancel(running: &Running, request: u64) {
    running.mailbox.act(Cancel {
        request_id: request.to_string(),
    });
}

fn respond(running: &Running, request: u64, pin: &str, repeated: &str, store: bool) {
    running.mailbox.act(Answer {
        request_id: request.to_string(),
        secret: secret(pin),
        repeated: secret(repeated),
        store,
    });
}

/// Calls the response action as a window does, and returns its attempt.
fn tried(running: &Running, request: u64, pin: &str, repeated: &str) -> AttemptKey {
    running.call(Answer {
        request_id: request.to_string(),
        secret: secret(pin),
        repeated: secret(repeated),
        store: false,
    })
}

#[tokio::test]
async fn a_program_is_welcomed_only_while_a_window_places_the_agent() {
    local(async {
        let running = start_idle(None).await;
        running.settled().await;
        assert!(
            UnixStream::connect(&running.socket).await.is_err(),
            "a socket nobody places an agent for"
        );

        running.mailbox.demand(placed());
        listening(&running.socket).await;
        connect(&running).await.hello().await;

        running.mailbox.demand(Demand::default());
        timeout(PATIENCE, async {
            while running.socket.exists() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the socket stayed");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_passphrase_goes_back_to_the_program_and_nowhere_else() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
        let request = state.request.clone().unwrap();
        assert_eq!(request.ask.error, "Bad Passphrase");
        assert_eq!(request.mode(), Mode::Pin);
        assert_eq!(state.queued, 0);
        // a command for another mode does nothing
        let id = request.id;
        running.mailbox.act(Confirm {
            request_id: id.to_string(),
            ok: true,
        });
        running.mailbox.act(Answer {
            request_id: id.to_string(),
            secret: secret("correct horse"),
            repeated: secret(""),
            store: false,
        });
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret("correct horse"),
                repeated: false
            })
        );
        // the answered request stays until gpg-agent's next command or the program's end
        assert_eq!(current(&running), id);
        assert!(!format!("{:?}", shown_state(&running)).contains("correct horse"));
        drop(program);
        let state = until(&mut running.snapshot, |state| state.request.is_none()).await;
        assert!(!format!("{state:?}").contains("correct horse"));
    })
    .await;
}

#[tokio::test]
async fn two_fields_that_differ_keep_the_request_and_fail_the_attempt_mismatch() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let mut ask = pin_ask();
        ask.repeat = Some("Repeat:".into());
        ask.repeat_error = "They differ".into();
        program.send(&ToShell::Ask(Box::new(ask))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        let id = current(&running);
        let differing = tried(&running, id, "one", "two");
        let value = running.attempt_ended(&differing).await;
        assert_eq!(
            value
                .failure::<PinentryFailureReason>()
                .map(|failure| failure.reason),
            Some(PinentryFailureReason::Mismatch)
        );
        assert_eq!(
            value.failed.map(|failed| failed.detail).as_deref(),
            Some("They differ")
        );
        assert_eq!(current(&running), id, "the request stays");
        let same = tried(&running, id, "one", "one");
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret("one"),
                repeated: true
            })
        );
        // gpg-agent checks it: busy until the program is done with the request
        assert_eq!(running.attempts.read(&same), AttemptValue::BUSY);
        drop(program);
        assert_eq!(running.attempt_ended(&same).await, AttemptValue::DONE);
    })
    .await;
}

#[tokio::test]
async fn confirmations_end_with_each_button() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let question = Ask {
            mode: Some(Mode::Confirm),
            not_ok: Some("No".into()),
            ..Ask::default()
        };
        for (button, answer) in [
            (Some(true), Reply::Confirmed),
            (Some(false), Reply::NotConfirmed),
            (None, Reply::Cancelled),
        ] {
            program
                .send(&ToShell::Ask(Box::new(question.clone())))
                .await;
            until(&mut running.snapshot, |state| state.request.is_some()).await;
            let id = current(&running);
            match button {
                Some(ok) => confirm(&running, id, ok),
                None => cancel(&running, id),
            }
            assert_eq!(program.receive().await, ToProgram::Answer(answer));
            until(&mut running.snapshot, |state| state.request.is_none()).await;
        }
        // a message has one button; the third one's answer is dropped
        program
            .send(&ToShell::Ask(Box::new(Ask {
                mode: Some(Mode::Message),
                ..Ask::default()
            })))
            .await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        let id = current(&running);
        running.mailbox.act(Confirm {
            request_id: id.to_string(),
            ok: false,
        });
        running.mailbox.act(Confirm {
            request_id: id.to_string(),
            ok: true,
        });
        assert_eq!(program.receive().await, ToProgram::Answer(Reply::Confirmed));
    })
    .await;
}

#[tokio::test]
async fn the_quality_is_asked_of_the_program_and_shown() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let mut ask = pin_ask();
        ask.quality_bar = Some("Quality:".into());
        program.send(&ToShell::Ask(Box::new(ask))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        let id = current(&running);
        running.mailbox.act(CheckQuality {
            request_id: id.to_string(),
            secret: secret("abc"),
        });
        assert_eq!(
            program.receive().await,
            ToProgram::CheckQuality(secret("abc"))
        );
        program.send(&ToShell::Quality(-30)).await;
        let state = until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.quality.is_some())
        })
        .await;
        assert_eq!(state.request.clone().unwrap().quality, Some(-30));
    })
    .await;
}

#[tokio::test]
async fn a_stopped_timeout_is_told_to_the_program_and_the_request_is_answered_after_it() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let ask = Ask {
            timeout: 1,
            ..pin_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
        assert!(state.request.clone().unwrap().ends_at.is_some());
        let id = current(&running);

        sleep(Duration::from_millis(300)).await;
        let stop = |running: &Running| {
            running.mailbox.act(StopTimeout {
                request_id: id.to_string(),
            });
        };
        stop(&running);
        assert_eq!(program.receive().await, ToProgram::StopTimeout);
        let state = until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.ends_at.is_none())
        })
        .await;
        assert!(state.request.is_some());

        // stopping again, or for another request, tells the program nothing
        stop(&running);
        running.mailbox.act(StopTimeout {
            request_id: (id + 1).to_string(),
        });
        sleep(Duration::from_millis(1200)).await;
        respond(&running, id, "late", "", false);
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret("late"),
                repeated: false
            })
        );
    })
    .await;
}

#[tokio::test]
async fn a_program_that_leaves_takes_its_request_along_and_the_next_one_shows() {
    local(async {
        let mut running = start().await;
        let mut first = connect(&running).await;
        let mut second = connect(&running).await;
        first.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        second
            .send(&ToShell::Ask(Box::new(Ask {
                description: "second".into(),
                ..pin_ask()
            })))
            .await;
        let state = until(&mut running.snapshot, |state| state.queued == 1).await;
        let first_id = state.request.clone().unwrap().id;
        drop(first);
        let state = until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.id != first_id)
        })
        .await;
        assert_eq!(state.request.clone().unwrap().ask.description, "second");
        assert_eq!(state.queued, 0);
    })
    .await;
}

#[tokio::test]
async fn a_request_made_under_the_lock_is_shown_only_after_the_unlock() {
    local(async {
        let mut running = start().await;
        running.screen.lock(LockState::Locked);
        let mut program = connect(&running).await;
        // nobody wants requests, and the grace for a window runs out while the lock holds
        program.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        sleep(Duration::from_millis(2500)).await;
        assert_eq!(
            shown_state(&running).request,
            None,
            "nothing is shown under the lock"
        );

        running.screen.lock(LockState::Unlocked);
        // the request waited: it shows now, and it wasn't refused for want of a window meanwhile
        let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
        assert_eq!(
            state.request.clone().unwrap().ask.description,
            "Unlock the key"
        );

        // a lock while it is shown takes it off the screen, and the unlock brings it back
        running.screen.lock(LockState::Locked);
        until(&mut running.snapshot, |state| state.request.is_none()).await;
        running.screen.lock(LockState::Unlocked);
        until(&mut running.snapshot, |state| state.request.is_some()).await;
    })
    .await;
}

#[tokio::test]
async fn a_request_that_waits_when_no_window_places_the_agent_any_more_is_refused() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        running.mailbox.demand(Demand::default());
        // the refusal, or the end of the connection, which the program reads as one
        let mut line = String::new();
        timeout(PATIENCE, program.read.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert!(line.is_empty() || line.contains("no window"), "{line}");
        until(&mut running.snapshot, |state| state.request.is_none()).await;
        assert!(!running.socket.exists());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn two_fields_that_differ_have_a_line_of_english_when_gpg_gave_none() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let mut ask = pin_ask();
        ask.error.clear();
        ask.repeat = Some("Repeat:".into());
        program.send(&ToShell::Ask(Box::new(ask))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        let id = current(&running);
        let key = tried(&running, id, "one", "two");
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<PinentryFailureReason>()
                .map(|failure| failure.reason),
            Some(PinentryFailureReason::Mismatch)
        );
        assert!(value.failed.is_some_and(|failed| !failed.detail.is_empty()));
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_socket_is_private_and_goes_when_the_service_stops() {
    local(async {
        let running = start().await;
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(&running.socket).unwrap().permissions(),
        );
        assert_eq!(mode & 0o777, 0o600);
        let socket = running.socket.clone();
        running.shutdown().await;
        assert!(!socket.exists());
    })
    .await;
}

#[tokio::test]
async fn a_service_that_stops_answers_the_waiting_requests_with_no_passphrase() {
    local(async {
        let mut running = start().await;
        let mut shown = connect(&running).await;
        let mut waiting = connect(&running).await;
        shown.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        waiting.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        until(&mut running.snapshot, |state| state.queued == 1).await;
        running.shutdown().await;
        // each connection ends, at most after a refusal
        for program in [&mut shown, &mut waiting] {
            let mut lines = String::new();
            timeout(PATIENCE, program.read.read_to_string(&mut lines))
                .await
                .unwrap()
                .unwrap();
            for line in lines.lines() {
                let message: ToProgram = serde_json::from_str(line).unwrap();
                assert!(
                    matches!(message, ToProgram::Answer(Reply::Refused(_))),
                    "{line}"
                );
            }
        }
    })
    .await;
}

#[tokio::test]
async fn an_action_typed_for_another_request_reaches_nothing() {
    local(async {
        let mut running = start().await;
        let mut first = connect(&running).await;
        let mut second = connect(&running).await;
        first.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        let typed_for = current(&running);
        let mut with_bar = pin_ask();
        with_bar.quality_bar = Some("Quality:".into());
        second.send(&ToShell::Ask(Box::new(with_bar))).await;
        until(&mut running.snapshot, |state| state.queued == 1).await;

        // the first program leaves, and the second request takes the dialog
        drop(first);
        until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.id != typed_for)
        })
        .await;
        let current_id = current(&running);
        running.mailbox.act(CheckQuality {
            request_id: typed_for.to_string(),
            secret: secret("half of it"),
        });
        running.mailbox.act(Answer {
            request_id: typed_for.to_string(),
            secret: secret("the whole passphrase"),
            repeated: secret(""),
            store: false,
        });
        running.mailbox.act(Cancel {
            request_id: typed_for.to_string(),
        });
        // long enough for a quality check that got through to be sent
        sleep(atria_pinentry::QUALITY_PAUSE * 2).await;
        // what the current request is sent, in order, and nothing before it
        running.mailbox.act(Answer {
            request_id: current_id.to_string(),
            secret: secret("for the second"),
            repeated: secret(""),
            store: false,
        });
        assert_eq!(
            second.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret("for the second"),
                repeated: false
            })
        );
    })
    .await;
}

#[tokio::test]
async fn the_process_gpg_agent_names_is_shown_by_its_name() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let own_name = std::fs::read_to_string("/proc/self/comm").unwrap();
        for (owner, expected) in [
            (Some(std::process::id()), Some(own_name.trim().to_owned())),
            (Some(4_000_000_000), Some("4000000000".to_owned())),
            (None, None),
        ] {
            program
                .send(&ToShell::Ask(Box::new(Ask { owner, ..pin_ask() })))
                .await;
            let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
            assert_eq!(
                state.request.clone().unwrap().requested_by,
                expected,
                "{owner:?}"
            );
            let id = current(&running);
            running.mailbox.act(Cancel {
                request_id: id.to_string(),
            });
            program.receive().await;
            until(&mut running.snapshot, |state| state.request.is_none()).await;
        }
    })
    .await;
}

#[tokio::test]
async fn quality_checks_wait_for_a_pause_in_typing() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let mut ask = pin_ask();
        ask.quality_bar = Some("Quality:".into());
        program.send(&ToShell::Ask(Box::new(ask))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        let id = current(&running);
        let last_key = std::time::Instant::now();
        for typed in ["a", "ab", "abc", "abcd"] {
            running.mailbox.act(CheckQuality {
                request_id: id.to_string(),
                secret: secret(typed),
            });
        }
        // one check, for what was typed last, after the pause
        assert_eq!(
            program.receive().await,
            ToProgram::CheckQuality(secret("abcd"))
        );
        assert!(
            last_key.elapsed() >= atria_pinentry::QUALITY_PAUSE,
            "{:?}",
            last_key.elapsed()
        );
        // and no other behind it: the next thing the program hears is the answer
        running.mailbox.act(Cancel {
            request_id: id.to_string(),
        });
        assert_eq!(program.receive().await, ToProgram::Answer(Reply::Cancelled));
    })
    .await;
}

#[tokio::test]
async fn a_quality_check_needs_a_passphrase_request_with_a_bar() {
    local(async {
        let no_bar = pin_ask();
        let confirmation = Ask {
            mode: Some(Mode::Confirm),
            quality_bar: Some("Quality:".into()),
            ..pin_ask()
        };
        for (what, ask) in [("no bar", no_bar), ("a confirmation", confirmation)] {
            let mut running = start().await;
            let mut program = connect(&running).await;
            program.send(&ToShell::Ask(Box::new(ask))).await;
            until(&mut running.snapshot, |state| state.request.is_some()).await;
            let id = current(&running);
            running.mailbox.act(CheckQuality {
                request_id: id.to_string(),
                secret: secret("abc"),
            });
            sleep(atria_pinentry::QUALITY_PAUSE * 2).await;
            running.mailbox.act(Cancel {
                request_id: id.to_string(),
            });
            assert_eq!(
                program.receive().await,
                ToProgram::Answer(Reply::Cancelled),
                "{what}"
            );
            running.shutdown().await;
        }
    })
    .await;
}

/// What a program says before a `GETPIN` that gpg-agent allows an external cache for.
fn cached_ask() -> Ask {
    Ask {
        error: String::new(),
        cache_key: Some(KEYGRIP.into()),
        ..pin_ask()
    }
}

/// Every line of every log the test binary's service wrote, for the tests that look for a secret
/// in it.
fn log() -> &'static Mutex<Vec<u8>> {
    static LOG: OnceLock<&'static Mutex<Vec<u8>>> = OnceLock::new();

    #[derive(Clone)]
    struct Writer(&'static Mutex<Vec<u8>>);

    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    LOG.get_or_init(|| {
        let buffer: &'static Mutex<Vec<u8>> = Box::leak(Box::default());
        let writer = Writer(buffer);
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_writer(move || writer.clone())
                .finish(),
        )
        .unwrap();
        buffer
    })
}

/// How the fake Secret Service answers `SearchItems`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Missing,
    Unlocked,
    /// A match that `Unlock` makes available at once, with no prompt.
    Locked,
    /// A match that `Unlock` makes available through a prompt that ends as `Dismissed` says.
    LockedWithPrompt(Dismissed),
    /// The call never returns.
    Hangs,
    /// The call returns after `UNLOCK_DIALOG`, as `KeePassXC`'s does once the user answers it: with
    /// the item when it is `Unlocked`, with nothing when the dialog was cancelled.
    Blocks(Unlocked),
    /// The item isn't there, and the call takes this long to say so.
    Slow(Duration),
    /// An unlocked item whose `Delete` returns a prompt that deletes it once the user confirmed,
    /// which takes this long, as `KeePassXC`'s does.
    Confirms(Duration),
}

/// Whether the user dismissed the password manager's prompt.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Dismissed(bool);

/// Whether the blocking call ends with the item.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Unlocked(bool);

/// What the user's answer to `KeePassXC`'s unlock dialog takes; longer than the second the
/// presence check gets.
const UNLOCK_DIALOG: Duration = Duration::from_millis(1500);

/// A Secret Service on a private bus, which records the methods called on it.
struct FakeSecrets {
    _connection: zbus::Connection,
    calls: Arc<Mutex<Vec<String>>>,
}

impl FakeSecrets {
    async fn start(bus: &PrivateBus, item: Item) -> Self {
        Self::start_with(bus, item, true).await
    }

    /// `has_default`: whether the alias `default` names a collection.
    async fn start_with(bus: &PrivateBus, item: Item, has_default: bool) -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let connection = zbus::connection::Builder::address(bus.address.as_str())
            .name("org.freedesktop.secrets")
            .serve_at(
                "/org/freedesktop/secrets",
                FakeService {
                    item,
                    has_default,
                    calls: Arc::clone(&calls),
                },
            )
            .serve_at(
                "/collection/default",
                FakeCollection {
                    locked: matches!(item, Item::Locked),
                    calls: Arc::clone(&calls),
                },
            )
            .serve_at(
                "/item/1",
                FakeItem {
                    confirms: matches!(item, Item::Confirms(_)),
                    calls: Arc::clone(&calls),
                },
            )
            .serve_at(
                "/prompt/2",
                FakeDeletePrompt {
                    delay: match item {
                        Item::Confirms(delay) => delay,
                        _ => Duration::ZERO,
                    },
                    calls: Arc::clone(&calls),
                },
            )
            .serve_at(
                "/prompt/1",
                FakePrompt {
                    calls: Arc::clone(&calls),
                    dismissed: matches!(item, Item::LockedWithPrompt(Dismissed(true))),
                },
            )
            .serve_at(
                "/session/1",
                FakeSession {
                    calls: Arc::clone(&calls),
                },
            )
            .build()
            .await
            .unwrap();
        Self {
            _connection: connection,
            calls,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

struct FakeService {
    item: Item,
    has_default: bool,
    calls: Arc<Mutex<Vec<String>>>,
}

fn path(text: &str) -> zbus::OwnedObjectPath {
    zbus::OwnedObjectPath::try_from(text).unwrap()
}

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl FakeService {
    async fn search_items(
        &self,
        attributes: HashMap<String, String>,
    ) -> (Vec<zbus::OwnedObjectPath>, Vec<zbus::OwnedObjectPath>) {
        self.calls.lock().unwrap().push("SearchItems".into());
        match self.item {
            Item::Hangs => std::future::pending::<()>().await,
            Item::Blocks(_) => sleep(UNLOCK_DIALOG).await,
            Item::Slow(delay) => sleep(delay).await,
            _ => {}
        }
        let right = attributes.get("xdg:schema").map(String::as_str)
            == Some("org.gnupg.Passphrase")
            && attributes.get("keygrip").map(String::as_str) == Some(KEYGRIP);
        match (right, self.item) {
            (true, Item::Unlocked | Item::Blocks(Unlocked(true)) | Item::Confirms(_)) => {
                (vec![path("/item/1")], vec![])
            }
            (true, Item::Locked | Item::LockedWithPrompt(_)) => (vec![], vec![path("/item/1")]),
            _ => (vec![], vec![]),
        }
    }

    fn unlock(
        &self,
        objects: Vec<zbus::ObjectPath<'_>>,
    ) -> (Vec<zbus::OwnedObjectPath>, zbus::OwnedObjectPath) {
        drop(objects);
        self.calls.lock().unwrap().push("Unlock".into());
        match self.item {
            Item::LockedWithPrompt(_) => (vec![], path("/prompt/1")),
            _ => (vec![path("/item/1")], path("/")),
        }
    }

    fn read_alias(&self, name: &str) -> zbus::OwnedObjectPath {
        self.calls.lock().unwrap().push(format!("ReadAlias {name}"));
        if self.has_default {
            path("/collection/default")
        } else {
            path("/")
        }
    }

    fn open_session(
        &self,
        algorithm: &str,
        input: zbus::Variant<'_>,
    ) -> (zbus::OwnedVariant, zbus::OwnedObjectPath) {
        drop(input);
        self.calls
            .lock()
            .unwrap()
            .push(format!("OpenSession {algorithm}"));
        (
            zbus::OwnedVariant::try_from(zbus::Variant::from(String::new())).unwrap(),
            path("/session/1"),
        )
    }

    fn get_secrets(
        &self,
        items: Vec<zbus::ObjectPath<'_>>,
        session: zbus::ObjectPath<'_>,
    ) -> HashMap<zbus::OwnedObjectPath, (zbus::OwnedObjectPath, Vec<u8>, Vec<u8>, String)> {
        drop(session);
        self.calls.lock().unwrap().push("GetSecrets".into());
        items
            .into_iter()
            .map(|item| {
                (
                    path(item.as_str()),
                    (
                        path("/session/1"),
                        vec![],
                        STORED.as_bytes().to_vec(),
                        "text/plain".into(),
                    ),
                )
            })
            .collect()
    }
}

struct FakeCollection {
    locked: bool,
    calls: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl FakeCollection {
    #[zbus(property)]
    fn locked(&self) -> bool {
        self.locked
    }

    /// Records the label, the attributes sorted, `replace`, and the secret's content type and
    /// value.
    fn create_item(
        &self,
        properties: HashMap<String, zbus::OwnedVariant>,
        secret: (zbus::OwnedObjectPath, Vec<u8>, Vec<u8>, String),
        replace: bool,
    ) -> (zbus::OwnedObjectPath, zbus::OwnedObjectPath) {
        let label = properties
            .get("org.freedesktop.Secret.Item.Label")
            .and_then(|value| String::try_from(value.try_clone().ok()?).ok())
            .unwrap_or_default();
        let attributes: HashMap<String, String> = properties
            .get("org.freedesktop.Secret.Item.Attributes")
            .and_then(|value| HashMap::try_from(value.try_clone().ok()?).ok())
            .unwrap_or_default();
        let mut attributes: Vec<_> = attributes
            .into_iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        attributes.sort();
        let (_session, _parameters, value, content_type) = secret;
        self.calls.lock().unwrap().push(format!(
            "CreateItem label={label:?} attributes={attributes:?} replace={replace} type={content_type:?} secret={:?}",
            String::from_utf8_lossy(&value)
        ));
        drop(properties);
        (path("/item/2"), path("/"))
    }
}

struct FakeItem {
    confirms: bool,
    calls: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl FakeItem {
    fn delete(&self) -> zbus::OwnedObjectPath {
        self.calls.lock().unwrap().push("Delete".into());
        path(if self.confirms { "/prompt/2" } else { "/" })
    }
}

struct FakePrompt {
    calls: Arc<Mutex<Vec<String>>>,
    dismissed: bool,
}

#[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
impl FakePrompt {
    async fn prompt(
        &self,
        window_id: &str,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        assert_eq!(window_id, "");
        self.calls.lock().unwrap().push("Prompt".into());
        Self::completed(
            &emitter,
            self.dismissed,
            zbus::OwnedVariant::try_from(zbus::Variant::from(String::new())).unwrap(),
        )
        .await?;
        Ok(())
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        dismissed: bool,
        result: zbus::OwnedVariant,
    ) -> zbus::Result<()>;
}

/// The prompt of a deletion: the item goes once the user confirmed.
struct FakeDeletePrompt {
    delay: Duration,
    calls: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
impl FakeDeletePrompt {
    async fn prompt(
        &self,
        window_id: &str,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        assert_eq!(window_id, "");
        self.calls.lock().unwrap().push("Prompt delete".into());
        sleep(self.delay).await;
        self.calls.lock().unwrap().push("Deleted".into());
        Self::completed(
            &emitter,
            false,
            zbus::OwnedVariant::try_from(zbus::Variant::from(String::new())).unwrap(),
        )
        .await?;
        Ok(())
    }

    #[zbus(signal)]
    async fn completed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        dismissed: bool,
        result: zbus::OwnedVariant,
    ) -> zbus::Result<()>;
}

struct FakeSession {
    calls: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.freedesktop.Secret.Session")]
impl FakeSession {
    fn close(&self) {
        self.calls.lock().unwrap().push("Close".into());
    }
}

/// The service with the fake's bus as its session bus.
async fn start_with_secrets(item: Item) -> (Running, FakeSecrets, PrivateBus) {
    let bus = PrivateBus::start();
    let fake = FakeSecrets::start(&bus, item).await;
    let running = start_on(&bus).await;
    (running, fake, bus)
}

/// The service with `bus` as its session bus.
async fn start_on(bus: &PrivateBus) -> Running {
    start_with(Some(bus.address.clone())).await
}

fn assert_secret_nowhere(state: &impl std::fmt::Debug) {
    assert!(!format!("{state:?}").contains(STORED));
    let log = String::from_utf8_lossy(&log().lock().unwrap()).into_owned();
    assert!(!log.contains(STORED), "the secret is in the log");
    assert!(!log.contains(KEYGRIP), "the key is in the log");
}

#[tokio::test]
async fn an_unlocked_item_answers_without_a_request() {
    local(async {
        let (running, fake, _bus) = start_with_secrets(Item::Unlocked).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret(STORED),
                repeated: false
            })
        );
        let state = shown_state(&running);
        assert!(state.request.is_none() && state.queued == 0, "{state:?}");
        assert_secret_nowhere(&state);
        assert_eq!(
            fake.calls(),
            ["SearchItems", "OpenSession plain", "GetSecrets", "Close"]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_item_that_is_not_there_shows_the_request() {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Missing).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        let state = until(&mut running.snapshot, |state| state.request.is_some()).await;
        assert!(
            state
                .request
                .as_ref()
                .is_some_and(|request| request.ask.cache_key.is_none())
        );
        assert_eq!(fake.calls(), ["SearchItems"]);
        running.shutdown().await;
    })
    .await;
}

async fn assert_answered(program: &mut Program) {
    assert_eq!(
        program.receive().await,
        ToProgram::Answer(Reply::Pin {
            pin: secret(STORED),
            repeated: false
        })
    );
}

#[tokio::test]
async fn a_locked_item_without_a_prompt_is_unlocked_and_answers() {
    local(async {
        let (running, fake, _bus) = start_with_secrets(Item::Locked).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        assert_answered(&mut program).await;
        assert!(shown_state(&running).request.is_none());
        assert_eq!(
            fake.calls(),
            [
                "SearchItems",
                "Unlock",
                "OpenSession plain",
                "GetSecrets",
                "Close"
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_locked_item_with_a_prompt_answers_once_the_prompt_completes() {
    local(async {
        let (running, fake, _bus) =
            start_with_secrets(Item::LockedWithPrompt(Dismissed(false))).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        assert_answered(&mut program).await;
        assert!(shown_state(&running).request.is_none());
        assert_eq!(
            fake.calls(),
            [
                "SearchItems",
                "Unlock",
                "Prompt",
                "OpenSession plain",
                "GetSecrets",
                "Close"
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_dismissed_prompt_shows_the_request() {
    local(async {
        let (mut running, fake, _bus) =
            start_with_secrets(Item::LockedWithPrompt(Dismissed(true))).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        assert_eq!(fake.calls(), ["SearchItems", "Unlock", "Prompt"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_search_that_waits_for_the_unlock_dialog_answers_and_shows_no_request_meanwhile() {
    local(async {
        let (running, fake, _bus) = start_with_secrets(Item::Blocks(Unlocked(true))).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        // past the first second, which only the presence check gets
        sleep(Duration::from_millis(1200)).await;
        assert!(shown_state(&running).request.is_none());
        assert_answered(&mut program).await;
        assert!(shown_state(&running).request.is_none());
        assert_eq!(
            fake.calls(),
            ["SearchItems", "OpenSession plain", "GetSecrets", "Close"]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_unlock_dialog_shows_the_request() {
    local(async {
        let (mut running, _fake, _bus) = start_with_secrets(Item::Blocks(Unlocked(false))).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        sleep(Duration::from_millis(1200)).await;
        assert!(shown_state(&running).request.is_none());
        until(&mut running.snapshot, |state| state.request.is_some()).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_with_a_timeout_stops_waiting_for_the_store_when_it_is_up() {
    local(async {
        let (mut running, _fake, _bus) = start_with_secrets(Item::Hangs).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            timeout: 1,
            ..cached_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        timeout(
            Duration::from_millis(1500),
            until(&mut running.snapshot, |state| state.request.is_some()),
        )
        .await
        .unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_with_a_timeout_waits_for_the_store_until_the_timeout_is_up() {
    local(async {
        let (running, _fake, _bus) = start_with_secrets(Item::Hangs).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            // far past the wait, so a slow machine can't reach it
            timeout: 3,
            ..cached_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        sleep(Duration::from_millis(500)).await;
        assert!(shown_state(&running).request.is_none());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn no_secret_service_shows_the_request_within_a_second_and_a_half() {
    local(async {
        let bus = PrivateBus::start();
        let mut running = start_on(&bus).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        timeout(
            Duration::from_millis(1500),
            until(&mut running.snapshot, |state| state.request.is_some()),
        )
        .await
        .unwrap();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_that_may_not_be_answered_from_the_store_is_not_looked_up() {
    local(async {
        let new_passphrase = Ask {
            repeat: Some("Repeat:".into()),
            ..cached_ask()
        };
        let confirmation = Ask {
            mode: Some(Mode::Confirm),
            ..cached_ask()
        };
        let no_key = Ask {
            cache_key: None,
            ..cached_ask()
        };
        for (what, ask) in [
            ("a repeat", new_passphrase),
            ("a confirmation", confirmation),
            ("no key", no_key),
        ] {
            let (mut running, fake, _bus) = start_with_secrets(Item::Unlocked).await;
            let mut program = connect(&running).await;
            program.send(&ToShell::Ask(Box::new(ask))).await;
            until(&mut running.snapshot, |state| state.request.is_some()).await;
            assert_eq!(fake.calls(), Vec::<String>::new(), "{what}");
            running.shutdown().await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_store_that_never_answers_is_waited_for() {
    local(async {
        let (running, _fake, _bus) = start_with_secrets(Item::Hangs).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        sleep(Duration::from_millis(1800)).await;
        assert!(shown_state(&running).request.is_none());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_program_that_leaves_during_the_lookup_takes_it_along() {
    local(async {
        let (running, _fake, _bus) = start_with_secrets(Item::Blocks(Unlocked(false))).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        drop(program);
        // past the end of the blocked search, which would queue the request if it still ran
        sleep(UNLOCK_DIALOG + Duration::from_millis(700)).await;
        assert!(shown_state(&running).request.is_none());
        running.shutdown().await;
    })
    .await;
}

/// What the fake records for a passphrase stored under the test's key.
fn created(secret: &str) -> String {
    format!(
        "CreateItem label=\"GnuPG: {KEYGRIP}\" attributes=[\"keygrip={KEYGRIP}\", \"stored-by=atria\", \"xdg:schema=org.gnupg.Passphrase\"] replace=true type=\"text/plain; charset=utf8\" secret={secret:?}"
    )
}

const TYPED: &str = "typed-by-the-user-0815";

async fn shown(running: &mut Running) -> atria_pinentry::Request {
    until(&mut running.snapshot, |state| state.request.is_some())
        .await
        .request
        .clone()
        .unwrap()
}

/// Waits until `fake` has recorded `count` calls.
async fn calls_reach(fake: &FakeSecrets, count: usize) -> Vec<String> {
    timeout(PATIENCE, async {
        loop {
            let calls = fake.calls();
            if calls.len() >= count {
                return calls;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

fn respond_typed(running: &Running, request: u64, store: bool) {
    respond(running, request, TYPED, "", store);
}

#[tokio::test]
async fn the_dialog_may_offer_to_store_a_passphrase_only_with_a_key_a_service_and_no_repeat() {
    local(async {
        let repeat = Ask {
            repeat: Some("Repeat:".into()),
            ..cached_ask()
        };
        let no_key = Ask {
            cache_key: None,
            ..cached_ask()
        };
        let refused_before = Ask {
            error: "Bad Passphrase (try 2 of 3)".into(),
            ..cached_ask()
        };
        for (what, ask, expected) in [
            ("a key", cached_ask(), true),
            ("a key after a wrong passphrase", refused_before, true),
            ("a repeat", repeat, false),
            ("no key", no_key, false),
        ] {
            let (mut running, _fake, _bus) = start_with_secrets(Item::Missing).await;
            let mut program = connect(&running).await;
            program.send(&ToShell::Ask(Box::new(ask))).await;
            assert_eq!(shown(&mut running).await.store_offered, expected, "{what}");
            running.shutdown().await;
        }
        let bus = PrivateBus::start();
        let mut running = start_on(&bus).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        assert!(
            !shown(&mut running).await.store_offered,
            "no Secret Service on the bus"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_passphrase_is_stored_after_it_went_back_when_the_user_asked() {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Missing).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        let id = shown(&mut running).await.id;
        respond_typed(&running, id, true);
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret(TYPED),
                repeated: false
            })
        );
        let calls = calls_reach(&fake, 5).await;
        assert_eq!(
            calls,
            [
                "SearchItems".to_owned(),
                "ReadAlias default".to_owned(),
                "OpenSession plain".to_owned(),
                created(TYPED),
                "Close".to_owned()
            ]
        );
        let state = shown_state(&running);
        assert!(!format!("{state:?}").contains(TYPED));
        let log = String::from_utf8_lossy(&log().lock().unwrap()).into_owned();
        assert!(!log.contains(TYPED), "the secret is in the log");
        assert!(!log.contains(KEYGRIP), "the key is in the log");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_locked_default_collection_is_unlocked_before_the_passphrase_is_stored() {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Locked).await;
        let mut program = connect(&running).await;
        // the lookup unlocks and answers; ask again after a wrong one to get a dialog
        let ask = Ask {
            error: "Bad Passphrase".into(),
            ..cached_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        let id = shown(&mut running).await.id;
        respond_typed(&running, id, true);
        program.receive().await;
        let calls = calls_reach(&fake, 5).await;
        assert_eq!(calls.get(1).map(String::as_str), Some("ReadAlias default"));
        assert_eq!(calls.get(2).map(String::as_str), Some("Unlock"));
        assert!(calls.contains(&created(TYPED)), "{calls:?}");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_passphrase_the_user_didnt_ask_to_store_is_not_stored() {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Missing).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        let id = shown(&mut running).await.id;
        respond_typed(&running, id, false);
        program.receive().await;
        sleep(Duration::from_millis(500)).await;
        assert_eq!(fake.calls(), ["SearchItems"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_that_couldnt_offer_storing_stores_nothing_whatever_the_callback_says() {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Missing).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            cache_key: None,
            ..cached_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        let id = shown(&mut running).await.id;
        respond_typed(&running, id, true);
        program.receive().await;
        sleep(Duration::from_millis(500)).await;
        assert_eq!(fake.calls(), Vec::<String>::new());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn no_default_collection_stores_nothing_and_the_passphrase_still_went_back() {
    local(async {
        let bus = PrivateBus::start();
        let fake = FakeSecrets::start_with(&bus, Item::Missing, false).await;
        let mut running = start_on(&bus).await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(cached_ask()))).await;
        let id = shown(&mut running).await.id;
        respond_typed(&running, id, true);
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret(TYPED),
                repeated: false
            })
        );
        sleep(Duration::from_millis(500)).await;
        assert_eq!(fake.calls(), ["SearchItems", "ReadAlias default"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_request_with_an_error_deletes_the_stored_items_before_the_dialog_shows() {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Unlocked).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            error: "Bad Passphrase (try 2 of 3)".into(),
            ..cached_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        let request = shown(&mut running).await;
        assert_eq!(fake.calls(), ["SearchItems", "Delete"]);
        assert!(request.store_offered);
        assert_eq!(request.ask.error, "Bad Passphrase (try 2 of 3)");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn locked_items_are_not_unlocked_to_be_cleared() {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Locked).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            error: "Bad Passphrase".into(),
            ..cached_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        shown(&mut running).await;
        assert_eq!(fake.calls(), ["SearchItems"]);
        running.shutdown().await;
    })
    .await;
}

/// How long the user takes to confirm a deletion, longer than the dialog waits for it.
const DELETE_DIALOG: Duration = Duration::from_millis(1800);

#[tokio::test]
async fn a_deletion_the_password_manager_confirms_is_run_before_the_dialog_shows() {
    local(async {
        let (mut running, fake, _bus) =
            start_with_secrets(Item::Confirms(Duration::from_millis(100))).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            error: "Bad Passphrase (try 2 of 3)".into(),
            ..cached_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        shown(&mut running).await;
        assert_eq!(
            fake.calls(),
            ["SearchItems", "Delete", "Prompt delete", "Deleted"]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_confirmation_that_takes_long_holds_the_dialog_back_for_a_second_and_the_save_waits_for_it()
 {
    local(async {
        let (mut running, fake, _bus) = start_with_secrets(Item::Confirms(DELETE_DIALOG)).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            error: "Bad Passphrase".into(),
            ..cached_ask()
        };
        let asked = std::time::Instant::now();
        program.send(&ToShell::Ask(Box::new(ask))).await;
        let request = shown(&mut running).await;
        let waited = asked.elapsed();
        assert!(
            waited < DELETE_DIALOG,
            "the dialog waited for the user: {waited:?}"
        );
        assert!(request.store_offered);
        assert!(!fake.calls().contains(&"Deleted".to_owned()));

        // the user types at once and saves: the deletion is not to remove what is saved
        respond_typed(&running, request.id, true);
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret(TYPED),
                repeated: false
            })
        );
        let calls = calls_reach(&fake, 8).await;
        let deleted = calls.iter().position(|call| call == "Deleted").unwrap();
        let saved = calls
            .iter()
            .position(|call| *call == created(TYPED))
            .unwrap();
        assert!(deleted < saved, "{calls:?}");
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn the_countdown_counts_from_the_request_not_from_the_end_of_the_lookup() {
    local(async {
        let (mut running, _fake, _bus) =
            start_with_secrets(Item::Slow(Duration::from_millis(3200))).await;
        let mut program = connect(&running).await;
        let ask = Ask {
            timeout: 30,
            ..cached_ask()
        };
        let arrival = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        program.send(&ToShell::Ask(Box::new(ask))).await;
        let request = shown(&mut running).await;
        // the request showed after the slow lookup, and its countdown didn't start then
        let ends_at = request.ends_at.unwrap();
        assert!(
            (arrival + 30..=arrival + 31).contains(&ends_at),
            "{ends_at} after {arrival}"
        );
        running.shutdown().await;
    })
    .await;
}

#[test]
fn a_window_that_places_the_agent_is_the_services_demand() {
    use atria_core::definition::{Demanded, Service as _};

    let definition = Pinentry::definition();
    let mut demanded = Demanded::default();
    demanded.call("Pinentry", "activity-pinentry-agent", Vec::new(), 1.0);
    let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
    assert!(demand.placed::<PinentryAgent>().is_some());
    assert_eq!(
        definition.demand(&Demanded::default(), &mut |_| {}),
        Demand::default()
    );
}

#[tokio::test]
async fn a_wrong_passphrase_fails_its_attempt_when_gpg_asks_again_with_its_error() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        let ask = Ask {
            error: String::new(),
            ..pin_ask()
        };
        program.send(&ToShell::Ask(Box::new(ask))).await;
        let first = until(&mut running.snapshot, |state| state.request.is_some()).await;
        let id = first.request.clone().unwrap().id;
        let key = tried(&running, id, "wr0ng-pass", "");
        assert_eq!(
            program.receive().await,
            ToProgram::Answer(Reply::Pin {
                pin: secret("wr0ng-pass"),
                repeated: false
            })
        );
        // gpg-agent checks it, and the answered request stays shown meanwhile
        assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
        assert_eq!(current(&running), id);
        let shown = format!("{:?}", running.attempts);
        assert!(
            !shown.contains("wr0ng-pass"),
            "the table holds the answer: {shown}"
        );
        // and asks again, with its error: a new request
        let again = Ask {
            error: "Bad Passphrase (try 2 of 3)".into(),
            ..pin_ask()
        };
        program.send(&ToShell::Ask(Box::new(again))).await;
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<PinentryFailureReason>()
                .map(|failure| failure.reason),
            Some(PinentryFailureReason::WrongSecret)
        );
        assert_eq!(
            value.failed.map(|failed| failed.detail).as_deref(),
            Some("Bad Passphrase (try 2 of 3)")
        );
        let next = until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.id != id)
        })
        .await;
        assert_eq!(
            next.request
                .as_ref()
                .map(|request| request.ask.error.clone()),
            Some("Bad Passphrase (try 2 of 3)".to_owned())
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answer_for_another_request_or_a_confirmation_fails_without_reaching_the_program() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        let id = until(&mut running.snapshot, |state| state.request.is_some())
            .await
            .request
            .clone()
            .unwrap()
            .id;
        let other = tried(&running, id + 1000, "x", "");
        assert_eq!(
            running
                .attempt_ended(&other)
                .await
                .failure::<PinentryFailureReason>()
                .map(|failure| failure.reason),
            Some(PinentryFailureReason::NotFound)
        );
        assert_eq!(current(&running), id, "the request is still asked");

        // a request that wants no passphrase
        program
            .send(&ToShell::Ask(Box::new(Ask {
                mode: Some(Mode::Confirm),
                ..Ask::default()
            })))
            .await;
        // (the same connection's new request replaces the first)
        let confirm_id = until(&mut running.snapshot, |state| {
            state
                .request
                .as_ref()
                .is_some_and(|request| request.id != id)
        })
        .await
        .request
        .clone()
        .unwrap()
        .id;
        let wrong_mode = tried(&running, confirm_id, "x", "");
        assert_eq!(
            running
                .attempt_ended(&wrong_mode)
                .await
                .failure::<PinentryFailureReason>()
                .map(|failure| failure.reason),
            Some(PinentryFailureReason::Invalid)
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answer_whose_program_leaves_before_it_fails_and_one_the_agent_stops_for_fails_too() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        let id = until(&mut running.snapshot, |state| state.request.is_some())
            .await
            .request
            .clone()
            .unwrap()
            .id;
        let key = tried(&running, id, "x", "");
        program.receive().await;
        assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
        // no window places the agent any more: the socket goes with what waits
        running.mailbox.demand(Demand::default());
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<PinentryFailureReason>()
                .map(|failure| failure.reason),
            Some(PinentryFailureReason::Failed),
            "{value:?}"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answered_request_stays_shown_and_takes_no_more_actions_until_the_program_ends() {
    local(async {
        let mut running = start().await;
        let mut program = connect(&running).await;
        program.send(&ToShell::Ask(Box::new(pin_ask()))).await;
        let id = until(&mut running.snapshot, |state| state.request.is_some())
            .await
            .request
            .clone()
            .unwrap()
            .id;
        let first = tried(&running, id, "one", "");
        program.receive().await;
        respond(&running, id, "two", "", false);
        cancel(&running, id);
        running.settled().await;
        assert_eq!(
            current(&running),
            id,
            "a cancel for an answered request does nothing"
        );
        assert!(
            timeout(Duration::from_millis(300), program.receive())
                .await
                .is_err(),
            "a second answer reached the program"
        );
        drop(program);
        assert_eq!(
            running.attempt_ended(&first).await.status,
            AttemptStatus::Done
        );
        until(&mut running.snapshot, |state| state.request.is_none()).await;
        running.shutdown().await;
    })
    .await;
}
