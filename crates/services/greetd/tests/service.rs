//! The greetd service on the actor runtime, against a fake greetd on a Unix socket of the test's
//! own, whose PAM stack each test scripts: password logins, two-factor logins with info messages,
//! wrong passwords, cancelling, switching users while greetd works, and greetd closing the
//! connection. Nothing reaches a real greetd or PAM. Each test runs on a `LocalSet`, where actors
//! run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use atria_core::definition::{AttemptKey, AttemptStatus, AttemptValue};
use atria_core::{Availability, Secret};
use atria_greetd::{
    Answer, Backends, Cancel, Failure, FailureKind, Greetd, GreetdConfig, GreetdFailureReason,
    GreetdState, LastSession, Login, Notice, NoticeKind, Prompt, PromptKind, Remembered, SessionId,
    Stage, Start, UserName,
};
use atria_headless_fakes::greetd::{self, Accounts, Step};
use atria_test_support::until;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio::task::LocalSet;

const PASSWD: &str = "\
root:x:0:0:System administrator:/root:/bin/bash
alice:x:1000:100:Alice Liddell:/home/alice:/bin/fish
bob:x:1001:100::/home/bob:/bin/bash
greeter:x:990:990::/var/empty:/bin/nologin
";

/// The shared fake greetd on a socket in a directory of its own, with a script for each user.
struct FakeGreetd {
    _dir: TempDir,
    socket: PathBuf,
    greetd: greetd::Greetd,
}

impl FakeGreetd {
    fn start(accounts: &[(&str, Vec<Step>)]) -> Self {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("greetd.sock");
        let accounts = Accounts::users(accounts.iter().cloned());
        Self {
            greetd: greetd::Greetd::listen(&socket, accounts).unwrap(),
            _dir: dir,
            socket,
        }
    }

    /// Every request received since the last call, in order.
    fn requests(&mut self) -> Vec<Value> {
        self.greetd.requests()
    }
}

fn password(answer: &'static str) -> Step {
    Step::password(answer)
}

fn types(requests: &[Value]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request["type"].as_str().unwrap())
        .collect()
}

/// The system the greeter reads: users, sessions, an avatar, and room for its files.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("passwd"), PASSWD).unwrap();
        let sessions = dir.path().join("wayland-sessions");
        fs::create_dir(&sessions).unwrap();
        fs::write(
            sessions.join("sway.desktop"),
            "[Desktop Entry]\nName=Sway\nExec=sway --unsupported-gpu %U\nDesktopNames=sway;wlroots\n",
        )
        .unwrap();
        fs::write(
            sessions.join("niri.desktop"),
            "[Desktop Entry]\nName=Niri\nExec=niri-session\n",
        )
        .unwrap();
        let icons = dir.path().join("icons");
        fs::create_dir(&icons).unwrap();
        fs::write(icons.join("alice"), "picture").unwrap();
        Self { dir }
    }

    fn backends(&self, greetd: Option<PathBuf>) -> Backends {
        Backends {
            greetd,
            sessions: vec![self.dir.path().join("wayland-sessions")],
            passwd: self.dir.path().join("passwd"),
            avatars: self.dir.path().join("icons"),
            memory: Some(self.memory()),
        }
    }

    fn memory(&self) -> PathBuf {
        self.dir.path().join("state/atria/greetd.json")
    }
}

type Running = atria_test_support::Running<Greetd>;

/// Runs a test on a `LocalSet`, where actors run.
async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

/// Waits until the service is unavailable and returns the error behind it.
async fn reach_unavailable(running: &mut Running) -> String {
    match running.until_unavailable().await {
        Availability::Unavailable { detail, .. } => detail,
        other => panic!("not unavailable: {other:?}"),
    }
}

/// How many times the service asked the runtime to quit.
type Quits = Arc<AtomicUsize>;

fn start(backends: Backends) -> Running {
    Running::start(GreetdConfig::new(backends, || {}))
}

/// A service whose requests to quit are counted.
fn start_counting(backends: Backends) -> (Running, Quits) {
    let quits = Quits::default();
    let counted = Arc::clone(&quits);
    let config = GreetdConfig::new(backends, move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    (Running::start(config), quits)
}

async fn available(fixture: &Fixture, greetd: &FakeGreetd) -> Running {
    let mut running = start(fixture.backends(Some(greetd.socket.clone())));
    running.until_available().await;
    running
}

/// The state the service published last.
fn published(running: &Running) -> GreetdState {
    (*running.snapshot.borrow().value).clone()
}

async fn until_login(running: &mut Running, login: &Stage) -> GreetdState {
    let snapshot = until(&mut running.snapshot, |state| state.login == *login).await;
    (*snapshot.value).clone()
}

fn login(running: &Running, user: &str, secret: Option<&str>) {
    running.mailbox.act(Login {
        user_id: user.into(),
        password: Secret::from(secret.unwrap_or_default()),
    });
}

fn answer(running: &Running, text: &str) {
    running.call(Answer {
        text: Secret::from(text),
    });
}

fn start_session(running: &Running, session: &str) {
    start_session_remembering(running, session, true);
}

fn start_session_remembering(running: &Running, session: &str, remember: bool) {
    running.call(Start {
        session_id: session.into(),
        remember,
    });
}

fn last(name: &str, session: &str) -> LastSession {
    LastSession {
        user: user(name),
        session: SessionId(session.into()),
    }
}

fn user(name: &str) -> UserName {
    UserName(name.into())
}

fn prompt(name: &str, kind: PromptKind, text: &str) -> Stage {
    Stage::Prompt {
        user: user(name),
        prompt: Prompt {
            kind,
            text: text.into(),
        },
    }
}

fn started(name: &str, session: &str) -> Stage {
    Stage::Started {
        user: user(name),
        session: SessionId(session.into()),
    }
}

fn authenticated(name: &str) -> Stage {
    Stage::Authenticated { user: user(name) }
}

#[tokio::test]
async fn the_choices_are_published_before_the_service_is_available() {
    local(async {
        let fixture = Fixture::new();
        let greetd = FakeGreetd::start(&[]);
        let running = available(&fixture, &greetd).await;

        let state = published(&running);
        assert_eq!(state.login, Stage::Idle);
        let users: Vec<_> = state
            .users
            .iter()
            .map(|user| {
                (
                    user.name.0.as_str(),
                    user.label.as_str(),
                    user.avatar.is_some(),
                )
            })
            .collect();
        assert_eq!(
            users,
            [("alice", "Alice Liddell", true), ("bob", "bob", false)]
        );
        let sessions: Vec<_> = state
            .sessions
            .iter()
            .map(|session| {
                (
                    session.id.0.as_str(),
                    session.name.as_str(),
                    session.command.as_str(),
                )
            })
            .collect();
        assert_eq!(
            sessions,
            [
                ("niri", "Niri", "niri-session"),
                ("sway", "Sway", "sway --unsupported-gpu")
            ]
        );
        assert_eq!(state.remembered, Remembered::default());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_password_given_with_the_login_starts_the_session_and_is_remembered() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[("alice", vec![password("hunter2")])]);
        let (mut running, quits) = start_counting(fixture.backends(Some(greetd.socket.clone())));
        running.until_available().await;

        login(&running, "alice", Some("hunter2"));
        until_login(&mut running, &authenticated("alice")).await;
        assert_eq!(
            quits.load(Ordering::SeqCst),
            0,
            "quit before the session started"
        );
        start_session(&running, "sway");
        let state = until_login(&mut running, &started("alice", "sway")).await;
        // asked once, after the state said so
        assert_eq!(quits.load(Ordering::SeqCst), 1);

        assert_eq!(
            greetd.requests(),
            [
                json!({"type": "create_session", "username": "alice"}),
                json!({"type": "post_auth_message_response", "response": "hunter2"}),
                json!({
                    "type": "start_session",
                    "cmd": ["sway --unsupported-gpu"],
                    "env": [
                        "XDG_SESSION_TYPE=wayland",
                        "XDG_SESSION_DESKTOP=sway",
                        "XDG_CURRENT_DESKTOP=sway:wlroots"
                    ]
                }),
            ]
        );
        let remembered = Remembered {
            user: Some(user("alice")),
            sessions: vec![last("alice", "sway")],
        };
        assert_eq!(state.remembered, remembered);
        // written before the state said so: the greeter may exit at once
        assert_eq!(
            fs::read_to_string(fixture.memory()).unwrap(),
            r#"{"user":"alice","sessions":[{"user":"alice","session":"sway"}]}"#
        );
        running.shutdown().await;

        // the next boot's greeter offers the same choice
        let running = available(&fixture, &greetd).await;
        assert_eq!(published(&running).remembered, remembered);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn each_user_gets_their_own_remembered_session() {
    local(async {
        let fixture = Fixture::new();
        let greetd =
            FakeGreetd::start(&[("alice", vec![password("a")]), ("bob", vec![password("b")])]);

        for (name, secret, session) in [("alice", "a", "sway"), ("bob", "b", "niri")] {
            let mut running = available(&fixture, &greetd).await;
            login(&running, name, Some(secret));
            start_session(&running, session);
            until_login(&mut running, &started(name, session)).await;
            running.shutdown().await;
        }

        // alice's sway survived bob's niri, and bob is the last user
        let mut running = available(&fixture, &greetd).await;
        assert_eq!(
            published(&running).remembered,
            Remembered {
                user: Some(user("bob")),
                sessions: vec![last("bob", "niri"), last("alice", "sway")],
            }
        );

        // alice again, with another session: hers is replaced, bob's stays
        login(&running, "alice", Some("a"));
        start_session(&running, "niri");
        until_login(&mut running, &started("alice", "niri")).await;
        assert_eq!(
            published(&running).remembered,
            Remembered {
                user: Some(user("alice")),
                sessions: vec![last("alice", "niri"), last("bob", "niri")],
            }
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_login_that_asks_not_to_be_remembered_changes_nothing() {
    local(async {
        let fixture = Fixture::new();
        let greetd =
            FakeGreetd::start(&[("alice", vec![password("a")]), ("bob", vec![password("b")])]);
        let mut running = available(&fixture, &greetd).await;
        login(&running, "alice", Some("a"));
        start_session(&running, "sway");
        until_login(&mut running, &started("alice", "sway")).await;
        running.shutdown().await;
        let before = fs::read_to_string(fixture.memory()).unwrap();

        let mut running = available(&fixture, &greetd).await;
        login(&running, "bob", Some("b"));
        start_session_remembering(&running, "niri", false);
        let state = until_login(&mut running, &started("bob", "niri")).await;
        assert_eq!(
            state.remembered,
            Remembered {
                user: Some(user("alice")),
                sessions: vec![last("alice", "sway")],
            }
        );
        assert_eq!(fs::read_to_string(fixture.memory()).unwrap(), before);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_question_shows_until_answered_and_the_session_starts_after() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[("alice", vec![password("hunter2")])]);
        let mut running = available(&fixture, &greetd).await;

        login(&running, "alice", None);
        until_login(
            &mut running,
            &prompt("alice", PromptKind::Secret, "Password:"),
        )
        .await;
        answer(&running, "hunter2");
        until_login(&mut running, &authenticated("alice")).await;
        start_session(&running, "niri");
        until_login(&mut running, &started("alice", "niri")).await;
        assert_eq!(
            types(&greetd.requests()),
            [
                "create_session",
                "post_auth_message_response",
                "start_session"
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn two_factor_shows_info_messages_and_asks_for_the_code() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[(
            "alice",
            vec![
                password("hunter2"),
                Step::info("A code was sent to your phone"),
                Step::secret("Verification code: ", "123456"),
            ],
        )]);
        let mut running = available(&fixture, &greetd).await;

        login(&running, "alice", Some("hunter2"));
        start_session(&running, "sway");
        let state = until_login(
            &mut running,
            &prompt("alice", PromptKind::Secret, "Verification code:"),
        )
        .await;
        assert_eq!(
            state.notices,
            [Notice {
                kind: NoticeKind::Info,
                text: "A code was sent to your phone".into()
            }]
        );
        answer(&running, "123456");
        until_login(&mut running, &started("alice", "sway")).await;
        let responses: Vec<Value> = greetd
            .requests()
            .into_iter()
            .filter(|request| request["type"] == "post_auth_message_response")
            .map(|request| request["response"].clone())
            .collect();
        assert_eq!(responses, [json!("hunter2"), Value::Null, json!("123456")]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_visible_question_is_the_users_and_the_password_waits_for_its_own() {
    local(async {
        let fixture = Fixture::new();
        let greetd = FakeGreetd::start(&[(
            "carol",
            vec![Step::visible("Token serial: ", "ABC"), password("hunter2")],
        )]);
        let mut running = available(&fixture, &greetd).await;

        // carol isn't listed: a hidden account logs in all the same
        login(&running, "carol", Some("hunter2"));
        until_login(
            &mut running,
            &prompt("carol", PromptKind::Visible, "Token serial:"),
        )
        .await;
        answer(&running, "ABC");
        until_login(&mut running, &authenticated("carol")).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_wrong_password_fails_and_the_next_try_succeeds() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[(
            "alice",
            vec![password("hunter2"), Step::error("Account expires tomorrow")],
        )]);
        let mut running = available(&fixture, &greetd).await;

        login(&running, "alice", Some("hunter3"));
        start_session(&running, "sway");
        let failed = Stage::Failed {
            user: user("alice"),
            failure: Failure {
                kind: FailureKind::Auth,
                message: "Authentication failure".into(),
            },
        };
        until_login(&mut running, &failed).await;

        login(&running, "alice", Some("hunter2"));
        start_session(&running, "sway");
        let state = until_login(&mut running, &started("alice", "sway")).await;
        assert_eq!(
            state.notices,
            [Notice {
                kind: NoticeKind::Error,
                text: "Account expires tomorrow".into()
            }]
        );
        // the failed login was cancelled, so greetd took the next one
        assert_eq!(
            types(&greetd.requests()),
            [
                "create_session",
                "post_auth_message_response",
                "cancel_session",
                "create_session",
                "post_auth_message_response",
                "post_auth_message_response",
                "start_session"
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn cancel_ends_the_login_and_another_can_begin() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[
            ("alice", vec![password("hunter2")]),
            ("bob", vec![password("swordfish")]),
        ]);
        let mut running = available(&fixture, &greetd).await;

        login(&running, "alice", None);
        until_login(
            &mut running,
            &prompt("alice", PromptKind::Secret, "Password:"),
        )
        .await;
        running.mailbox.act(Cancel);
        until_login(&mut running, &Stage::Idle).await;
        login(&running, "bob", None);
        until_login(
            &mut running,
            &prompt("bob", PromptKind::Secret, "Password:"),
        )
        .await;
        assert_eq!(
            types(&greetd.requests()),
            ["create_session", "cancel_session", "create_session"]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_login_while_a_module_waits_replaces_it_once_greetd_answers() {
    local(async {
        let fixture = Fixture::new();
        let touch = Arc::new(Notify::new());
        let mut greetd = FakeGreetd::start(&[
            (
                "alice",
                vec![Step::Hold(Arc::clone(&touch)), password("hunter2")],
            ),
            ("bob", vec![password("swordfish")]),
        ]);
        let mut running = available(&fixture, &greetd).await;

        login(&running, "alice", None);
        until_login(
            &mut running,
            &Stage::Busy {
                user: user("alice"),
            },
        )
        .await;
        login(&running, "bob", Some("swordfish"));
        until_login(&mut running, &Stage::Busy { user: user("bob") }).await;
        touch.notify_one();
        until_login(&mut running, &authenticated("bob")).await;
        assert_eq!(
            greetd.requests(),
            [
                json!({"type": "create_session", "username": "alice"}),
                json!({"type": "cancel_session"}),
                json!({"type": "create_session", "username": "bob"}),
                json!({"type": "post_auth_message_response", "response": "swordfish"}),
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_remembered_choice_counts_while_it_is_still_listed() {
    local(async {
    let fixture = Fixture::new();
    let greetd = FakeGreetd::start(&[]);
    fs::create_dir_all(fixture.memory().parent().unwrap()).unwrap();

    // a file without sessions remembers its user only
    fs::write(fixture.memory(), r#"{"user":"bob","session":"niri"}"#).unwrap();
    let running = available(&fixture, &greetd).await;
    assert_eq!(
        published(&running).remembered,
        Remembered {
            user: Some(user("bob")),
            sessions: Vec::new(),
        }
    );
    running.shutdown().await;

    // a user or a session that is gone is left out, the rest stays
    fs::write(
        fixture.memory(),
        r#"{"user":"alice","sessions":[{"user":"zed","session":"sway"},{"user":"bob","session":"gnome"},{"user":"alice","session":"sway"}]}"#,
    )
    .unwrap();
    let running = available(&fixture, &greetd).await;
    assert_eq!(
        published(&running).remembered,
        Remembered {
            user: Some(user("alice")),
            sessions: vec![last("alice", "sway")],
        }
    );
    running.shutdown().await;

    fs::write(fixture.memory(), r#"{"user":"zed","session":"gnome"}"#).unwrap();
    let running = available(&fixture, &greetd).await;
    assert_eq!(published(&running).remembered, Remembered::default());
    running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn outside_greetd_the_service_is_unavailable_and_publishes_nothing() {
    local(async {
        let fixture = Fixture::new();
        let mut running = start(fixture.backends(None));
        let reason = reach_unavailable(&mut running).await;
        assert_eq!(reason, "not started by greetd (GREETD_SOCK is unset)");
        assert_eq!(published(&running), GreetdState::default());
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_missing_socket_is_unavailable() {
    local(async {
        let fixture = Fixture::new();
        let socket = fixture.dir.path().join("greetd.sock");
        let mut running = start(fixture.backends(Some(socket.clone())));
        let reason = reach_unavailable(&mut running).await;
        assert!(
            reason.starts_with(&format!("connecting to greetd at {}: ", socket.display())),
            "{reason}"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_login_sent_while_the_service_restarts_is_dropped() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[
            ("alice", vec![Step::Hangup]),
            ("bob", vec![password("swordfish")]),
        ]);
        let mut running = available(&fixture, &greetd).await;
        login(&running, "alice", None);
        reach_unavailable(&mut running).await;
        greetd.requests();

        // the password of an unattended greeter, queued for whoever runs next
        login(&running, "bob", Some("swordfish"));
        running.reach(&Availability::Available).await;
        login(&running, "bob", None);
        until_login(
            &mut running,
            &prompt("bob", PromptKind::Secret, "Password:"),
        )
        .await;
        // only the login typed after the restart reached greetd: the stale one was dropped
        assert_eq!(types(&greetd.requests()), ["create_session"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn greetd_closing_the_connection_restarts_the_service_with_no_login() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[
            ("alice", vec![Step::Hangup]),
            ("bob", vec![password("swordfish")]),
        ]);
        let mut running = available(&fixture, &greetd).await;

        login(&running, "alice", None);
        let reason = reach_unavailable(&mut running).await;
        assert_eq!(reason, "greetd closed the connection");
        running.reach(&Availability::Available).await;
        until_login(&mut running, &Stage::Idle).await;
        login(&running, "bob", None);
        until_login(
            &mut running,
            &prompt("bob", PromptKind::Secret, "Password:"),
        )
        .await;
        assert_eq!(
            types(&greetd.requests()),
            ["create_session", "create_session"]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn actions_without_their_moment_change_nothing() {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[("alice", vec![password("hunter2")])]);
        let mut running = available(&fixture, &greetd).await;

        answer(&running, "hunter2");
        start_session(&running, "sway");
        running.mailbox.act(Cancel);
        login(&running, "", None);
        login(&running, "alice", None);
        start_session(&running, "gnome");
        until_login(
            &mut running,
            &prompt("alice", PromptKind::Secret, "Password:"),
        )
        .await;
        answer(&running, "hunter2");
        // the unlisted session was dropped: nothing starts by itself
        until_login(&mut running, &authenticated("alice")).await;
        assert_eq!(
            types(&greetd.requests()),
            ["create_session", "post_auth_message_response"]
        );
        running.shutdown().await;
    })
    .await;
}

/// The attempt once it has failed, whatever it was before.
async fn failed(running: &Running, key: &AttemptKey) -> AttemptValue {
    running
        .attempt_until(key, |value| value.status == AttemptStatus::Failed)
        .await
}

fn logging_in(user: &str, password: &str) -> Login {
    Login {
        user_id: user.into(),
        password: Secret::from(password),
    }
}

#[tokio::test]
async fn a_wrong_password_fails_the_one_attempt_wrong_secret_and_the_next_try_is_done() {
    local(async {
        let fixture = Fixture::new();
        let greetd = FakeGreetd::start(&[("alice", vec![password("hunter2")])]);
        let mut running = available(&fixture, &greetd).await;

        let key = running.call(logging_in("alice", "wr0ng-pass"));
        start_session(&running, "sway");
        let value = running.attempt_ended(&key).await;
        assert_eq!(
            value
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::WrongSecret)
        );
        assert_eq!(
            value.failed.map(|failed| failed.detail).as_deref(),
            Some("Authentication failure")
        );
        let shown = format!("{:?}", running.attempts);
        assert!(
            !shown.contains("wr0ng-pass"),
            "the table holds the password: {shown}"
        );

        let key = running.call(logging_in("alice", "hunter2"));
        start_session(&running, "sway");
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        until_login(&mut running, &started("alice", "sway")).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_question_ends_the_attempt_done_and_an_answer_begins_it_again_for_a_window() {
    local(async {
        let fixture = Fixture::new();
        let greetd = FakeGreetd::start(&[("alice", vec![password("hunter2")])]);
        let mut running = available(&fixture, &greetd).await;

        let key = running.call(logging_in("alice", ""));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        until_login(
            &mut running,
            &prompt("alice", PromptKind::Secret, "Password:"),
        )
        .await;
        answer(&running, "wr0ng-pass");
        assert_eq!(
            failed(&running, &key)
                .await
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::WrongSecret)
        );

        let key = running.call(logging_in("alice", ""));
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        answer(&running, "hunter2");
        until_login(&mut running, &authenticated("alice")).await;
        assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_login_without_a_user_fails_invalid_and_an_answer_or_start_without_a_conversation_reaches_nothing()
 {
    local(async {
        let fixture = Fixture::new();
        let mut greetd = FakeGreetd::start(&[("alice", vec![password("hunter2")])]);
        let running = available(&fixture, &greetd).await;

        let nobody = running.call(logging_in("", ""));
        assert_eq!(
            running
                .attempt_ended(&nobody)
                .await
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::Invalid)
        );
        // each begins the login's attempt again and ends it as the login stands: no login
        answer(&running, "x");
        assert_eq!(
            running
                .attempt_ended(&nobody)
                .await
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::Cancelled)
        );
        start_session(&running, "sway");
        assert_eq!(
            running
                .attempt_ended(&nobody)
                .await
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::Cancelled)
        );
        let key = running.call(logging_in("alice", ""));
        running.attempt_ended(&key).await;
        start_session(&running, "gnome");
        running.settled().await;
        assert_eq!(types(&greetd.requests()), ["create_session"]);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_login_is_busy_while_a_module_waits_and_cancel_ends_it_cancelled() {
    local(async {
        let fixture = Fixture::new();
        let touch = Arc::new(Notify::new());
        let greetd = FakeGreetd::start(&[(
            "alice",
            vec![Step::Hold(Arc::clone(&touch)), password("hunter2")],
        )]);
        let mut running = available(&fixture, &greetd).await;

        let key = running.call(logging_in("alice", ""));
        until_login(
            &mut running,
            &Stage::Busy {
                user: user("alice"),
            },
        )
        .await;
        assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
        running.mailbox.act(Cancel);
        assert_eq!(
            running
                .attempt_ended(&key)
                .await
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::Cancelled)
        );
        touch.notify_one();
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_answer_whose_connection_greetd_closes_mid_check_fails_unavailable() {
    local(async {
        let fixture = Fixture::new();
        let greetd = FakeGreetd::start(&[("alice", vec![password("hunter2"), Step::Hangup])]);
        let mut running = available(&fixture, &greetd).await;

        let key = running.call(logging_in("alice", ""));
        running.attempt_ended(&key).await;
        until_login(
            &mut running,
            &prompt("alice", PromptKind::Secret, "Password:"),
        )
        .await;
        answer(&running, "hunter2");
        let value = failed(&running, &key).await;
        assert_eq!(
            value
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::Unavailable),
            "{value:?}"
        );
        // and the restarted service has no login: nothing started by itself
        running.reach(&Availability::Available).await;
        until_login(&mut running, &Stage::Idle).await;
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_login_made_while_the_service_is_unavailable_is_refused_at_once() {
    local(async {
        let fixture = Fixture::new();
        let mut running = start(fixture.backends(None));
        reach_unavailable(&mut running).await;
        let key = running.call(logging_in("alice", "hunter2"));
        assert_eq!(
            running
                .attempt_ended(&key)
                .await
                .failure::<GreetdFailureReason>()
                .map(|failure| failure.reason),
            Some(GreetdFailureReason::Unavailable)
        );
        running.shutdown().await;
    })
    .await;
}
