//! The example greeter's multi-step login (`examples/greeter`) against a greetd of the test's own:
//! the fake of `atria-headless-fakes` on a socket the shell finds by `GREETD_SOCK`, with a PAM
//! stack that asks a password, shows an info message and asks a code. The session's own fake
//! greetd (`scenarios/greeter.toml`) is not used: these tests stop and restart greetd, and read
//! every request it got. Nothing reaches a real greetd or PAM.
//!
//! The greeter lists the users of a passwd file of the test's own (`ATRIA_TEST_GREETD_PASSWD`), so a
//! login is tried in Nix's build sandbox too, whose `/etc/passwd` has nobody to list.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use atria_e2e::{Session, Shell, Window, eventually, expect, repo};
use atria_headless_fakes::greetd::{Accounts, Greetd, Step};
use serde_json::Value;
use tempfile::TempDir;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use super::SHELL;

const PASSWORD: &str = "hunter2";
const CODE: &str = "123456";
const INFO: &str = "A code was sent to your phone.";
const CODE_PROMPT: &str = "Verification code";
const REACHED_NOT: &str = "greetd isn't reached: logins do nothing";
const REFUSED: &str = "wrong password";

fn stack() -> Accounts {
    Accounts::everyone(vec![
        Step::password(PASSWORD),
        Step::info(INFO),
        Step::secret("Verification code: ", CODE),
    ])
}

/// A fake greetd on `socket`, served by a runtime of its own on a thread of its own, until it is
/// stopped or dropped: its socket file stays behind, as a greetd that died leaves it.
struct FakeGreetd {
    greetd: Greetd,
    stop: Option<oneshot::Sender<()>>,
    driver: Option<std::thread::JoinHandle<()>>,
    _runtime: Arc<Runtime>,
}

impl FakeGreetd {
    fn start(socket: &Path, accounts: Accounts) -> Self {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime"),
        );
        let (stop, stopped) = oneshot::channel::<()>();
        let driver = {
            let runtime = Arc::clone(&runtime);
            std::thread::spawn(move || runtime.block_on(async { drop(stopped.await) }))
        };
        let greetd = {
            let _inside = runtime.enter();
            Greetd::listen(socket, accounts).expect("the fake greetd listens")
        };
        Self {
            greetd,
            stop: Some(stop),
            driver: Some(driver),
            _runtime: runtime,
        }
    }

    fn requests(&mut self) -> Vec<Value> {
        self.greetd.requests()
    }
}

impl Drop for FakeGreetd {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            // a driver that has gone already has nothing left to stop
            let _sent = stop.send(());
        }
        if let Some(driver) = self.driver.take() {
            drop(driver.join());
        }
    }
}

/// The greeter on a greetd of the test's own, and what the test needs to type into it.
struct Rig {
    // the order of the fields is the order they go: the shell first, the fake it talks to after
    shell: Shell,
    greetd: Option<FakeGreetd>,
    seen: Vec<Value>,
    socket: PathBuf,
    _dir: TempDir,
}

impl Rig {
    /// The greeter running, with one user to log in as, on the PAM stack of `stack`.
    fn start(session: &Session) -> Self {
        Self::start_with(session, stack())
    }

    /// The greeter running on a PAM stack of the test's own.
    fn start_with(session: &Session, accounts: Accounts) -> Self {
        assert_eq!(
            session.outputs().len(),
            1,
            "the greeter's window is one per output"
        );
        let dir = TempDir::new().expect("a directory");
        let socket = dir.path().join("greetd.sock");
        let share = dir.path().join("share");
        fs::create_dir_all(share.join("wayland-sessions")).expect("the sessions' directory");
        fs::write(
            share.join("wayland-sessions/test.desktop"),
            "[Desktop Entry]\nName=Test session\nExec=test-session --flag\n",
        )
        .expect("a session");
        let passwd = dir.path().join("passwd");
        fs::write(
            &passwd,
            "tester:x:1000:1000:Test User:/home/tester:/bin/sh\n",
        )
        .expect("a passwd");
        let greetd = FakeGreetd::start(&socket, accounts);
        let shell = Shell::builder(SHELL, repo("examples/greeter"))
            .env("GREETD_SOCK", socket.display().to_string())
            .env("XDG_DATA_DIRS", share.display().to_string())
            .env("ATRIA_TEST_GREETD_PASSWD", passwd.display().to_string())
            .start();
        let rig = Self {
            shell,
            greetd: Some(greetd),
            seen: Vec::new(),
            socket,
            _dir: dir,
        };
        let greeter = rig.greeter();
        expect(&greeter).to_be_shown();
        rig.shell.wait_until_available("Greetd");
        expect(&greeter).to_have_keyboard();
        // the form shows its state once the service has read the users
        expect(greeter.label("Log in")).to_have_count(1);
        // the test's own user, not the machine's
        expect(greeter.label("Test User").with_role("button")).to_have_count(1);
        expect(greeter.label("no users")).to_have_count(0);
        rig
    }

    fn greeter(&self) -> Window {
        self.shell.window("atria-greeter")
    }

    /// The password field, which is the answer field of every step too.
    fn field(&self) -> atria_e2e::Locator {
        self.greeter().role("text-input")
    }

    /// Types `text` and Return into the greeter.
    fn answer(&self, text: &str) {
        self.shell.keyboard().type_text(text);
        self.shell.keyboard().key("Return");
    }

    fn expect_asking(&self, what: &str) {
        let field = self.field();
        eventually(&format!("the greeter to ask for {what}"), || {
            field.count() == 1 && field.label().starts_with(what)
        });
    }

    /// What greetd got since the last call, kept.
    fn requests(&mut self) -> &[Value] {
        if let Some(greetd) = &mut self.greetd {
            self.seen.extend(greetd.requests());
        }
        &self.seen
    }

    /// The answers the greeter sent, in order.
    fn answers(&mut self) -> Vec<String> {
        self.requests()
            .iter()
            .filter(|request| request["type"] == "post_auth_message_response")
            .filter_map(|request| request["response"].as_str().map(str::to_owned))
            .collect()
    }

    fn types(&mut self) -> Vec<String> {
        self.requests()
            .iter()
            .filter_map(|request| request["type"].as_str().map(str::to_owned))
            .collect()
    }

    /// Waits until greetd was asked to start the session, and checks what it was asked for.
    fn expect_session_started(&mut self) {
        let mut started = None;
        eventually("greetd to be asked to start the session", || {
            started = self
                .requests()
                .iter()
                .find(|request| request["type"] == "start_session")
                .cloned();
            started.is_some()
        });
        let started = started.expect("the request");
        assert_eq!(
            started["cmd"],
            // the desktop file's `Exec` as one string, which greetd runs through the user's shell
            serde_json::json!(["test-session --flag"]),
            "{started}"
        );
        // greetd starts the session when the greeter is gone: it ends itself
        assert!(
            self.shell.wait_for_exit().success(),
            "the greeter ends cleanly after the login"
        );
    }
}

/// The second factor: the code is asked after the info message, which is shown with the question; a
/// wrong code is refused, the login starts again from the password and asks for the code again, and
/// the right one starts the session.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_second_factor_is_asked_after_the_info_message_a_wrong_code_is_refused_and_the_right_one_logs_in()
 {
    let session = Session::require();
    let mut rig = Rig::start(&session);
    let greeter = rig.greeter();
    expect(rig.field()).to_have_count(1);
    assert_eq!(rig.field().label(), "password");

    rig.answer(PASSWORD);
    rig.expect_asking(CODE_PROMPT);
    expect(greeter.label(INFO)).to_have_count(1);
    assert_eq!(rig.answers(), [PASSWORD], "only the password was sent");

    rig.answer("000000");
    expect(greeter.label(REFUSED)).to_have_count(1);
    // the stack begins again: the login asks from the start, and the code again after the password
    assert_eq!(rig.field().label(), "password");
    assert_eq!(rig.answers(), [PASSWORD, "000000"]);
    rig.answer(PASSWORD);
    rig.expect_asking(CODE_PROMPT);
    expect(greeter.label(INFO)).to_have_count(1);

    rig.answer(CODE);
    rig.expect_session_started();
    assert_eq!(rig.answers(), [PASSWORD, "000000", PASSWORD, CODE]);
}

/// A module that waits itself (a security key's touch) leaves the login's attempt busy, which the
/// greeter shows as it checks, until the module answers.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_module_that_waits_shows_the_login_checking_until_it_answers() {
    let session = Session::require();
    let touch = Arc::new(tokio::sync::Notify::new());
    let mut rig = Rig::start_with(
        &session,
        Accounts::everyone(vec![
            Step::Hold(Arc::clone(&touch)),
            Step::password(PASSWORD),
        ]),
    );
    let greeter = rig.greeter();
    expect(greeter.label("checking…")).to_have_count(0);

    rig.answer(PASSWORD);
    expect(greeter.label("checking…")).to_have_count(1);
    touch.notify_one();
    rig.expect_session_started();
}

/// Escape in the middle of the second factor cancels the login at greetd and returns the greeter
/// to the start; the login then works from the password as if nothing happened.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn escape_in_the_second_factor_cancels_and_another_login_works() {
    let session = Session::require();
    let mut rig = Rig::start(&session);
    let greeter = rig.greeter();

    rig.answer(PASSWORD);
    rig.expect_asking(CODE_PROMPT);
    expect(greeter.label(INFO)).to_have_count(1);
    rig.shell.keyboard().key("Escape");
    eventually("the greeter back at the start", || {
        rig.field().count() == 1 && rig.field().label() == "password"
    });
    expect(greeter.label(INFO)).to_have_count(0);
    expect(greeter.label(REFUSED)).to_have_count(0);
    assert!(
        rig.types().contains(&"cancel_session".to_owned()),
        "greetd was told: {:?}",
        rig.types()
    );
    assert!(
        !rig.types().contains(&"start_session".to_owned()),
        "a cancelled login started a session"
    );

    rig.answer(PASSWORD);
    rig.expect_asking(CODE_PROMPT);
    rig.answer(CODE);
    rig.expect_session_started();
    assert_eq!(rig.answers(), [PASSWORD, PASSWORD, CODE]);
}

/// greetd going away in the middle of a login leaves the greeter on a message that says so, not
/// waiting for it; when greetd is back the greeter is at the start again and logs in.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn greetd_going_away_mid_login_shows_it_and_the_greeter_logs_in_when_it_is_back() {
    let session = Session::require();
    let mut rig = Rig::start(&session);
    let greeter = rig.greeter();

    rig.answer(PASSWORD);
    rig.expect_asking(CODE_PROMPT);
    // greetd dies: its socket file stays, and nobody answers on it. The greeter hears of it when
    // it next writes, which is the answer the user gives
    drop(rig.greetd.take());
    rig.answer(CODE);
    eventually("the greeter to say that greetd is gone", || {
        greeter.label(REACHED_NOT).count() == 1
    });
    expect(greeter.label(INFO)).to_have_count(0);

    // greetd is back on the same socket: the greeter finds it and starts over
    rig.greetd = Some(FakeGreetd::start(&rig.socket, stack()));
    eventually("the greeter to reach greetd again", || {
        greeter.label(REACHED_NOT).count() == 0
            && rig.field().count() == 1
            && rig.field().label() == "password"
    });
    let before = rig.requests().len();
    assert_eq!(before, 0, "the new greetd heard nothing yet");
    rig.answer(PASSWORD);
    rig.expect_asking(CODE_PROMPT);
    rig.answer(CODE);
    rig.expect_session_started();
    assert_eq!(rig.answers(), [PASSWORD, CODE]);
}
