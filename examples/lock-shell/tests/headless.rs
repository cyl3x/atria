//! The lock against the headless session's sway: a shell killed while the session is locked
//! leaves it locked (sway paints solid red), and a restarted shell takes the abandoned lock over
//! and unlocks with the right password only. Ignored elsewhere, since it locks the
//! session it runs in, which must be a headless one:
//! `headless run cargo test -p lock-shell --test headless -- --ignored`. It adds and removes
//! outputs, so a session runs it last.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::assert_matches;
use std::io::Write as _;
use std::process::Command;
use std::time::Duration;

use atria_e2e::{
    Button, PadButton, PadKind, PolkitRequest, Session, Shell, eventually, expect, repo,
};
use atria_ipc::{self as ipc, Request, Response};
use lock_shell::TOUCHES;

/// Waits for the clock, which no event ends: the lock's own timers are what a test of them measures.
#[expect(
    clippy::disallowed_methods,
    reason = "the lock windows' timers run on the clock, and the test waits for them"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

const LOCK_SHELL: &str = env!("CARGO_BIN_EXE_lock-shell");
const LOCKER: &str = "atria-lock";
const PASSWORD: &str = "open-sesame";

fn start(config: &std::path::Path) -> Shell {
    Shell::builder(LOCK_SHELL, config)
        .config_as_first_argument()
        .start()
}

/// The session of a lock test. A test that fails while the session is locked would leave sway
/// locked for every test after it (a killed lock client leaves the lock, and a new shell can only
/// take it over), so on a panic this starts the shell again, which finds the marker and takes the
/// lock over, and unlocks it with the fixed password. Declared before the test's shell, it runs
/// after the shell is gone.
struct UnlocksOnFailure(Session);

fn session_that_unlocks_on_failure() -> UnlocksOnFailure {
    UnlocksOnFailure(Session::require())
}

impl std::ops::Deref for UnlocksOnFailure {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.0
    }
}

impl Drop for UnlocksOnFailure {
    fn drop(&mut self) {
        if !std::thread::panicking() || !marker().exists() {
            return;
        }
        // a panic here during an unwind aborts the whole test binary: say it and carry on
        let session = &self.0;
        let unlocked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let shell = start(&repo("examples/features/lock"));
            eventually("the lock windows again", || lock_windows(&shell) > 0);
            unlock(session, &shell);
            eventually("the marker's removal", || !marker().exists());
        }));
        if unlocked.is_err() {
            eprintln!("the failed test left the session locked, and unlocking it failed too");
        }
    }
}

/// The outputs that show a lock window.
fn locked_outputs(shell: &Shell) -> Vec<String> {
    shell
        .stats()
        .windows
        .into_iter()
        .filter(|window| window.namespace == LOCKER && window.shown)
        .filter_map(|window| window.output)
        .collect()
}

fn lock_windows(shell: &Shell) -> usize {
    locked_outputs(shell).len()
}

/// What a password field reports for `text`: a bullet for each character, never the text.
fn bullets(text: &str) -> String {
    text.chars().map(|_| '\u{2022}').collect()
}

/// The file that records that the session is locked, in the shell's runtime directory.
fn marker() -> std::path::PathBuf {
    ipc::runtime_dir()
        .expect("the session's runtime directory")
        .join("locked")
}

/// Whether the first output is nothing but the abandoned lock's red, the colour sway fills an
/// output with while a lock has no client. Grim's scaling filter leaves a little less than full
/// red, so it is a small copy of the output, and every pixel is mostly red.
fn abandoned(session: &Session) -> bool {
    let output = Command::new("grim")
        .args(["-s", "0.05", "-t", "ppm", "-o"])
        .arg(session.outputs().first().expect("an output"))
        .arg("-")
        .output()
        .expect("running grim");
    assert!(output.status.success(), "grim failed");
    let ppm = output.stdout;
    // "P6\nW H\n255\n" and then the pixels
    let header_end = ppm
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .nth(2)
        .map(|(at, _)| at + 1)
        .expect("a ppm header");
    ppm.get(header_end..)
        .expect("pixels")
        .as_chunks::<3>()
        .0
        .iter()
        .all(|&[red, green, blue]| red > 200 && green < 40 && blue < 40)
}

/// Types `password` and Return into the lock window that has the keyboard.
///
/// Sway gives a lock surface the keyboard some time after it appears and drops the keys typed
/// before, and the password field shows what arrived: a letter is typed until one shows, then
/// replaced by the password.
fn enter(session: &Session, shell: &Shell, password: &str) {
    let fields: Vec<_> = locked_outputs(shell)
        .iter()
        .map(|output| shell.window(LOCKER).on_output(output).id("password"))
        .collect();
    eventually("a lock field to take keys", || {
        session.keyboard().type_text("x");
        fields.iter().any(|field| !field.value().is_empty())
    });
    session.keyboard().chord("Ctrl+a");
    session.keyboard().type_text(password);
    session.keyboard().key("Return");
}

/// The `lock-keys` config: a window with exclusive keyboard focus beside the lock window.
fn keys_shell() -> Shell {
    start(&repo("examples/lock-shell/tests/configs/lock-keys"))
}

/// Types into the lock windows until a lock field shows text, which proves they have the
/// keyboard (sway gives it some time after they appear).
fn type_into_the_lock(session: &Session, shell: &Shell) {
    let fields: Vec<_> = locked_outputs(shell)
        .iter()
        .map(|output| shell.window(LOCKER).on_output(output).id("password"))
        .collect();
    eventually("a lock field to take the keys", || {
        session.keyboard().type_text("x");
        fields.iter().any(|field| !field.value().is_empty())
    });
}

/// Unlocks, and checks that the window with the keyboard takes keys again.
fn unlock_and_type_into(session: &Session, shell: &Shell, field: &atria_e2e::Locator) {
    enter(session, shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(shell) == 0);
    eventually("the window to take keys again", || {
        session.keyboard().type_text("z");
        field.value().contains('z')
    });
}

/// Types a wrong password five times into the lock windows, each counted before the next.
fn refuse_five_times(session: &Session, shell: &Shell) {
    let phases = lock_fields(shell, "phase");
    for refused in 1..=5 {
        session.keyboard().chord("Ctrl+a");
        session.keyboard().type_text("bad");
        session.keyboard().key("Return");
        eventually("the refusal to be counted", || {
            phases
                .iter()
                .any(|phase| phase.text().contains(&format!("failures {refused}")))
        });
    }
}

/// A window that asks for the keyboard and is shown during the lock doesn't get it: sway gives a
/// layer surface of the locking client the keyboard when it maps, so the platform places every
/// layer surface without keyboard interactivity while the session is locked.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_shown_during_the_lock_takes_no_keys_and_takes_them_after_the_unlock() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = keys_shell();
    let dialog = shell.window("test-lock-keys");
    let field = dialog.id("field");
    shell.wait_until_available("Lock");

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    shell.show("test-lock-keys");
    eventually("the dialog shown", || {
        shell
            .stats()
            .windows
            .iter()
            .any(|window| window.namespace == "test-lock-keys" && window.shown)
    });

    type_into_the_lock(&session, &shell);
    session.keyboard().type_text("secret");
    // the lock windows got them: the keys of the whole typing are out of the dialog's reach
    assert_eq!(field.value(), "", "the dialog took keys during the lock");

    unlock_and_type_into(&session, &shell, &field);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A normal window mapped during the lock is covered and gets no keys from sway, which has no
/// layer-focus path for it; the compositor gives it the keyboard when the lock ends.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_normal_window_shown_during_the_lock_takes_no_keys_and_takes_them_after_the_unlock() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = keys_shell();
    let dialog = shell.window("test-lock-normal");
    let field = dialog.id("field");
    shell.wait_until_available("Lock");

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    shell.show("test-lock-normal");
    eventually("the dialog mapped in sway's tree", || {
        session.sway_window("test-lock-normal").is_some()
    });

    type_into_the_lock(&session, &shell);
    session.keyboard().type_text("secret");
    assert_eq!(
        field.value(),
        "",
        "the normal window took keys during the lock"
    );

    // no click: the compositor refocuses the window the lock covered
    unlock_and_type_into(&session, &shell, &field);
    assert!(shell.quit(), "the shell left with a failure");
}

/// The other order: the window already has the keyboard when the lock starts.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_with_the_keyboard_when_the_lock_starts_loses_it_and_takes_it_after_the_unlock() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = keys_shell();
    let dialog = shell.window("test-lock-keys");
    let field = dialog.id("field");
    shell.wait_until_available("Lock");

    shell.opens(&dialog, || shell.show("test-lock-keys"));
    eventually("the dialog to take keys", || {
        session.keyboard().type_text("a");
        !field.value().is_empty()
    });
    let before = field.value();

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    type_into_the_lock(&session, &shell);
    session.keyboard().type_text("secret");
    assert_eq!(
        field.value(),
        before,
        "the dialog took keys during the lock"
    );

    // mapped again during the lock, it asks for the keyboard anew
    shell.hide("test-lock-keys");
    eventually("the dialog hidden", || {
        !shell
            .stats()
            .windows
            .iter()
            .any(|window| window.namespace == "test-lock-keys" && window.shown)
    });
    shell.show("test-lock-keys");
    eventually("the dialog shown again", || {
        shell
            .stats()
            .windows
            .iter()
            .any(|window| window.namespace == "test-lock-keys" && window.shown)
    });
    type_into_the_lock(&session, &shell);
    session.keyboard().type_text("secret");
    assert_eq!(
        field.value(),
        before,
        "the dialog took keys when shown again during the lock"
    );

    unlock_and_type_into(&session, &shell, &field);
    assert!(shell.quit(), "the shell left with a failure");
}

/// Starts the `lock-keys` config's shell, waits for its bar and the lock service.
fn keys_shell_with_bar() -> (Shell, atria_e2e::Window) {
    drop(std::fs::remove_file(marker()));
    let shell = keys_shell();
    let bar = shell.window("test-lock-bar");
    expect(&bar).to_be_shown();
    shell.wait_until_available("Lock");
    (shell, bar)
}

/// Unlocks with the right password and waits for the lock windows to go.
fn unlock(session: &Session, shell: &Shell) {
    enter(session, shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(shell) == 0);
}

/// A drag from another program that hovers a window when the lock starts ends there: the window
/// is told it left, no drag is taken during the lock, and a drag is taken again after it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_hovering_a_window_when_the_lock_starts_ends_and_none_is_taken_during_the_lock() {
    let session = session_that_unlocks_on_failure();
    let (shell, _bar) = keys_shell_with_bar();
    let drops = shell.window("test-lock-drop");
    expect(&drops).to_be_shown();
    let (x, y, width, height) = session.output_rect();
    let source = session.open_drag_source(
        &["text/plain"],
        "x",
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
        (x + width / 2, y + height / 2),
    );
    let grab = |source: &atria_e2e::DragSource| {
        let entered = source.count("entered");
        let started = source.count("started");
        let left = source.count("left");
        session
            .pointer()
            .move_to(x + width / 2 + 32, y + height / 2 + 32);
        eventually("the pointer to enter the source", || {
            source.count("entered") > entered
        });
        session.pointer().press(Button::Left);
        eventually("the drag to start", || source.count("started") > started);
        eventually("the compositor to take the drag", || {
            source.count("left") > left
        });
    };
    let over = (x + width - 100, y + height - 50);

    grab(&source);
    session.pointer().move_to(over.0, over.1);
    expect(drops.id("state")).to_have_text("over");
    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    expect(drops.id("state")).to_have_text("away");
    // no drag is taken during the lock, however it moves
    let asks = drops.id("asks").text();
    session.pointer().move_to(x + 10, y + 10);
    session.pointer().move_to(over.0, over.1);
    session.pointer().move_to(over.0 + 5, over.1 + 5);
    expect(drops.id("state")).to_have_text("away");
    session.pointer().release(Button::Left);
    eventually("the source to be cancelled", || {
        source.count("cancelled") == 1
    });
    assert_eq!(source.count("dropped"), 0);
    assert_eq!(drops.id("asks").text(), asks);

    // sway doesn't give the keyboard back to the lock windows after a drag that ended during the
    // lock, with or without this platform taking drags, so the password can't be typed: a new
    // shell takes the lock over, as it does after a crash
    drop(source);
    shell.kill();
    let shell = keys_shell();
    eventually("the lock windows again", || lock_windows(&shell) > 0);
    unlock(&session, &shell);
    let drops = shell.window("test-lock-drop");
    let source = session.open_drag_source(
        &["text/plain"],
        "x",
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
        (x + width / 2, y + height / 2),
    );
    eventually("the window to be shown", || {
        shell
            .stats()
            .windows
            .iter()
            .any(|window| window.namespace == "test-lock-drop" && window.shown)
    });
    grab(&source);
    session.pointer().move_to(over.0, over.1);
    expect(drops.id("state")).to_have_text("over");
    eventually("the source to hear the action", || {
        source.count("action:copy") > 0
    });
    session.pointer().release(Button::Left);
    eventually("the drop to be taken", || source.count("finished") == 1);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A dismissable popup takes `xdg_popup.grab`, and wlroots' popup keyboard grab keeps the keyboard
/// on the popup whatever focus changes: a popup open when the lock starts would get the password.
/// The platform closes every popup before it asks for the lock.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_open_when_the_lock_starts_is_closed_and_the_lock_gets_the_keys() {
    let session = session_that_unlocks_on_failure();
    let (shell, bar) = keys_shell_with_bar();

    bar.id("open").click();
    expect(bar.id("popup")).to_be_visible();

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    type_into_the_lock(&session, &shell);
    expect(bar.id("popup")).to_have_count(0);

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A popup asked for during the lock takes no grab either.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_opened_during_the_lock_is_closed_at_once_and_takes_no_keys() {
    let session = session_that_unlocks_on_failure();
    let (shell, bar) = keys_shell_with_bar();

    // a click first, so that the shell holds a serial a grab could use
    bar.id("count").click();
    expect(bar.id("clicks")).to_have_text("1");

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    type_into_the_lock(&session, &shell);
    bar.id("open").activate();
    expect(bar.id("popup")).to_have_count(0);
    // replaces what the field has: a popup's grab would have taken these keys
    session.keyboard().chord("Ctrl+a");
    session.keyboard().type_text("abc");
    let fields: Vec<_> = locked_outputs(&shell)
        .iter()
        .map(|output| shell.window(LOCKER).on_output(output).id("password"))
        .collect();
    eventually("the lock field to take the keys after the popup", || {
        // a password field reports a bullet for each character, never the text
        fields
            .iter()
            .any(|field| field.value() == "\u{2022}\u{2022}\u{2022}")
    });

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A window with exclusive keyboard focus shown while a popup of another window holds a grab gets
/// the keys: the platform closes the shell's grabbing popups first.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_exclusive_window_shown_over_an_open_popup_gets_the_keys() {
    let session = session_that_unlocks_on_failure();
    let (shell, bar) = keys_shell_with_bar();
    let field = shell.window("test-lock-keys").id("field");

    bar.id("open").click();
    expect(bar.id("popup")).to_be_visible();

    shell.show("test-lock-keys");
    eventually("the dialog to take keys", || {
        session.keyboard().type_text("a");
        !field.value().is_empty()
    });
    expect(bar.id("popup")).to_have_count(0);

    assert!(shell.quit(), "the shell left with a failure");
}

/// A window that turns exclusive while a popup of another window holds a grab gets the keys, as one
/// that is shown exclusive does: the platform closes the shell's grabbing popups when its
/// placement changes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_turns_exclusive_over_an_open_popup_gets_the_keys() {
    let session = session_that_unlocks_on_failure();
    let (shell, bar) = keys_shell_with_bar();
    let field = shell.window("test-lock-switch").id("field");

    bar.id("open").click();
    expect(bar.id("popup")).to_be_visible();

    shell.call("grab", &[]);
    expect(bar.id("popup")).to_have_count(0);
    eventually("the window to take keys", || {
        session.keyboard().type_text("a");
        !field.value().is_empty()
    });

    assert!(shell.quit(), "the shell left with a failure");
}

/// The example shell's lock screen shows its on-screen keyboard when the password field is
/// touched, and the keys type into the field with `Keyboard.send`. The lock window must be the only one
/// with its namespace for the kit's tap, so the session has one output.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_tap_on_the_lock_screens_password_field_shows_the_keyboard_that_types_into_it() {
    let session = session_that_unlocks_on_failure();
    assert_eq!(session.outputs().len(), 1, "the kit taps one lock window");
    drop(std::fs::remove_file(marker()));
    session.fakes().logind().clear_log();
    let shell = start(&repo("tests/e2e-shell"));
    shell.wait_until_available("Lock");
    session.fakes().logind().lock();
    eventually("the lock window", || lock_windows(&shell) == 1);
    type_into_the_lock(&session, &shell);
    let window = shell.window(LOCKER);
    let field = window.id("password");
    expect(window.id("key-h")).to_have_count(0);

    field.tap();
    expect(window.id("key-h")).to_have_count(1);
    expect(window.id("key-hide")).to_have_count(0);
    let before = field.value().chars().count();
    window.id("key-h").tap();
    window.id("key-i").tap();
    eventually("the taps to type", || {
        field.value().chars().count() == before + 2
    });
    window.id("key-backspace").tap();
    eventually("Backspace to delete", || {
        field.value().chars().count() == before + 1
    });

    enter(&session, &shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// Starts the shell of `examples/features/lock`, locks, and types until a lock field has the keys.
fn locked_feature_shell(session: &Session) -> Shell {
    drop(std::fs::remove_file(marker()));
    let shell = start(&repo("examples/features/lock"));
    shell.wait_until_available("Lock");
    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    type_into_the_lock(session, &shell);
    shell
}

/// The lock windows' fields, and the texts that warn about the keyboard.
fn lock_fields(shell: &Shell, id: &str) -> Vec<atria_e2e::Locator> {
    locked_outputs(shell)
        .iter()
        .map(|output| shell.window(LOCKER).on_output(output).id(id))
        .collect()
}

fn warned_of_the_keyboard(shell: &Shell) -> usize {
    std::fs::read_to_string(shell.dir().join("shell.log"))
        .unwrap_or_default()
        .matches("another client has the keyboard during the lock")
        .count()
}

/// sway gives another client's layer surface that maps during the lock the keyboard, which takes it
/// from the lock surface without anyone telling the lock screen. The platform notices the leave
/// that no lock surface's enter follows, warns, publishes `Lock.keyboard-elsewhere` and makes the
/// lock surface again, which sway gives the keyboard when it maps.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_client_that_takes_the_keyboard_during_the_lock_is_noticed_and_the_keyboard_comes_back() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);

    let overlay = session.open_overlay("e2e-grab");
    eventually(
        "the lock to notice that another client has the keyboard",
        || warned_of_the_keyboard(&shell) > 0,
    );
    eventually("the keyboard to leave the other client", || {
        !overlay.keyboard_focused()
    });
    // replaces what the field has
    let fields = lock_fields(&shell, "password");
    eventually("a lock field to take keys again", || {
        session.keyboard().chord("Ctrl+a");
        session.keyboard().type_text("abc");
        fields.iter().any(|field| field.value() == bullets("abc"))
    });
    let warnings = lock_fields(&shell, "keyboard");
    eventually("the warning to go", || {
        warnings.iter().all(|text| text.text().is_empty())
    });

    drop(overlay);
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A keyboard that goes away during the lock (a Bluetooth keyboard asleep, a KVM switched away, the
/// only keyboard unplugged) takes the seat's keyboard with it: sway sends the lock surface a leave
/// and nobody has a keyboard. That's no other client taking it: no warning, no new lock surface,
/// and the field takes keys when a keyboard is back, however often it goes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_keyboard_that_goes_away_during_the_lock_is_no_other_client() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);
    let fields = lock_fields(&shell, "password");

    // more often than the lock surface is made again, so a miscount would leave the warning up
    for round in 0..4 {
        session.keyboard().unplug();
        eventually(
            &format!("a lock field to take keys again ({round})"),
            || {
                session.keyboard().chord("Ctrl+a");
                session.keyboard().type_text("abc");
                fields.iter().any(|field| field.value() == bullets("abc"))
            },
        );
    }
    assert_eq!(warned_of_the_keyboard(&shell), 0);
    let warnings = lock_fields(&shell, "keyboard");
    assert!(warnings.iter().all(|text| text.text().is_empty()));

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// sway sends a client that gets the keyboard no keymap while the seat has no active keyboard (the
/// one in use was unplugged and none has sent a key since), and sctk drops an `enter` that no keymap
/// precedes. A shell that restarts into the lock then had no keyboard in its lock windows until a
/// click made sway send the enter again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shell_relocked_while_the_seat_has_no_active_keyboard_gets_the_keyboard() {
    let session = session_that_unlocks_on_failure();
    let config = repo("examples/features/lock");
    let outputs = session.outputs().len();
    let shell = locked_feature_shell(&session);
    // the kit's keyboard typed, so it is the active one; the spare is on the seat and silent
    let mut spare = session.keyboard().spare();
    session.keyboard().unplug();

    let status = shell.terminate();
    assert!(
        !status.success(),
        "SIGTERM while locked ended with {status}"
    );
    let shell = start(&config);
    eventually("the lock windows again", || lock_windows(&shell) == outputs);
    let cues = |id: &str| -> Vec<String> {
        lock_fields(&shell, id)
            .iter()
            .map(atria_e2e::Locator::text)
            .collect()
    };
    eventually(
        "a lock window with the keyboard and its focus cue, no key sent",
        || {
            cues("has-keyboard") == vec!["keyboard here"; outputs]
                && cues("focus") == vec!["field focused"; outputs]
        },
    );

    let fields = lock_fields(&shell, "password");
    eventually("the spare keyboard's keys in the field", || {
        spare.chord("Ctrl+a");
        spare.type_text("abc");
        fields.iter().any(|field| field.value() == bullets("abc"))
    });
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A process that holds a virtual keyboard for steps handed to it, as `headless keyboard --hold`
/// does; it ends when this is dropped.
struct HeldKeyboard {
    child: std::process::Child,
    socket: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl HeldKeyboard {
    fn hold() -> Self {
        let dir = tempfile::tempdir().expect("a directory for the socket");
        let socket = dir.path().join("keyboard.sock");
        let child = Command::new("headless-input")
            .arg("serve")
            .arg(&socket)
            .spawn()
            .expect("headless-input");
        eventually("the held keyboard's socket", || socket.exists());
        Self {
            child,
            socket,
            _dir: dir,
        }
    }

    /// Hands `steps` to the held keyboard, as `headless input` does while one is held.
    fn input(&self, steps: &[&str]) {
        let output = Command::new("headless-input")
            .arg("--via")
            .arg(&self.socket)
            .args(steps)
            .output()
            .expect("headless-input");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

impl Drop for HeldKeyboard {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// `headless input` while a keyboard is held types through it, so the seat's active keyboard is
/// never a temporary one that goes with the call; a client that starts afterwards gets a keymap.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn input_calls_while_a_keyboard_is_held_leave_the_seat_an_active_keyboard() {
    let session = session_that_unlocks_on_failure();
    let held = HeldKeyboard::hold();
    held.input(&["key", "a", "sleep", "0.1", "key", "b"]);
    held.input(&["key", "c"]);
    let overlay = session.open_overlay("held-keyboard");
    eventually("the overlay to get the keyboard", || {
        overlay.keyboard_focused()
    });
    assert!(overlay.has_keymap(), "the seat has no active keyboard");
    let refused = Command::new("headless-input")
        .arg("--via")
        .arg(&held.socket)
        .arg("key")
        .arg("NoSuchKey")
        .output()
        .expect("headless-input");
    assert!(!refused.status.success(), "a typo in a step was accepted");
    drop(overlay);
}

/// Types `abc` over the field's text until exactly one lock window shows it, and checks that this
/// window alone shows the focus cue and has the keyboard.
fn assert_keys_cue_and_keyboard_agree(session: &Session, shell: &Shell, outputs: &[String]) {
    let views = |outputs: &[String]| -> Vec<(String, String, String)> {
        outputs
            .iter()
            .map(|output| {
                let window = shell.window(LOCKER).on_output(output);
                (
                    window.id("password").value(),
                    window.id("focus").text(),
                    window.id("has-keyboard").text(),
                )
            })
            .collect()
    };
    eventually("the typed text in one lock window", || {
        session.keyboard().chord("Ctrl+a");
        session.keyboard().type_text("abc");
        views(outputs)
            .iter()
            .filter(|view| view.0 == bullets("abc"))
            .count()
            == 1
    });
    let views = views(outputs);
    for (output, (text, cue, keyboard)) in outputs.iter().zip(&views) {
        let typed = *text == bullets("abc");
        assert_eq!(
            (cue.as_str(), keyboard.as_str()),
            if typed {
                ("field focused", "keyboard here")
            } else {
                ("field unfocused", "no keyboard")
            },
            "{output}: the keys, the focus cue and has-keyboard disagree: {views:?}"
        );
    }
}

/// With several outputs the keys, the field's focus cue and `Surface.has-keyboard` are on the one
/// lock window the compositor gave the keyboard to, and follow it if a click moves it (sway 1.12
/// doesn't: the keyboard stays where it is).
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_keys_the_focus_cue_and_has_keyboard_are_on_the_same_lock_window() {
    let session = session_that_unlocks_on_failure();
    // the tests that unplug outputs run before this one
    let _outputs = session.keep_outputs();
    while session.outputs().len() < 2 {
        session.create_output();
    }
    let shell = locked_feature_shell(&session);
    let outputs = locked_outputs(&shell);
    assert!(
        outputs.len() >= 2,
        "a session with two outputs: {outputs:?}"
    );
    assert_keys_cue_and_keyboard_agree(&session, &shell, &outputs);
    for output in &outputs {
        let (x, y, width, height) = session.output_rect_of(output);
        session.pointer().move_to(x + width / 2, y + height / 2);
        session.pointer().click();
        assert_keys_cue_and_keyboard_agree(&session, &shell, &outputs);
    }
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// Which lock windows hold the keyboard and which show the field as focused, per output.
fn keyboard_and_focus(shell: &Shell, outputs: &[String]) -> Vec<(String, String, String)> {
    outputs
        .iter()
        .map(|output| {
            let window = shell.window(LOCKER).on_output(output);
            (
                output.clone(),
                window.id("has-keyboard").text(),
                window.id("focus").text(),
            )
        })
        .collect()
}

/// Whether the keyboard is on one window and the field shows the focus there and nowhere else.
fn focus_follows_the_keyboard(views: &[(String, String, String)]) -> bool {
    let holders = views
        .iter()
        .filter(|view| view.1 == "keyboard here")
        .count();
    holders == 1
        && views
            .iter()
            .all(|(_, keyboard, focus)| (focus == "field focused") == (keyboard == "keyboard here"))
}

/// The field shows the focus on exactly the windows that have the keyboard, and the keyboard is on
/// one of them.
fn assert_focus_follows_the_keyboard(shell: &Shell, outputs: &[String]) {
    let views = keyboard_and_focus(shell, outputs);
    let holders = views
        .iter()
        .filter(|view| view.1 == "keyboard here")
        .count();
    assert_eq!(holders, 1, "one window has the keyboard: {views:?}");
    for (output, keyboard, focus) in &views {
        assert_eq!(
            focus == "field focused",
            keyboard == "keyboard here",
            "{output}: the focus cue and has-keyboard disagree: {views:?}"
        );
    }
}

/// A lock window whose `SecretField` has `autofocus` (examples/features/lock-refocus), as a config
/// that follows the convention does, on a fresh shell's first lock: the focus asked for
/// after the windows are shown shows in the window that has the keyboard only.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_field_focused_after_the_show_has_the_focus_cue_in_the_window_with_the_keyboard_only() {
    let session = session_that_unlocks_on_failure();
    // the tests that unplug outputs run before this one
    let _outputs = session.keep_outputs();
    while session.outputs().len() < 2 {
        session.create_output();
    }
    drop(std::fs::remove_file(marker()));
    // the seat has a keyboard from the first moment: sway gives it to a lock surface when it maps
    session.keyboard().key("Shift_L");
    let shell = start(&repo("examples/features/lock-refocus"));
    shell.wait_until_available("Lock");
    shell.call("lock", &[]);
    let every_output = session.outputs().len();
    eventually("a lock window on every output", || {
        lock_windows(&shell) >= every_output
    });
    let outputs = locked_outputs(&shell);
    // the keyboard and the focus reach the windows in events of their own, so the cue is awaited
    // on the state the assertion is about instead of a fixed time after the keyboard
    eventually("the focus cue on the one window with the keyboard", || {
        focus_follows_the_keyboard(&keyboard_and_focus(&shell, &outputs))
    });
    assert_focus_follows_the_keyboard(&shell, &outputs);
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// The field is disabled while another client holds the keyboard and while the wait after wrong
/// passwords lasts, and focuses itself when it's enabled again: the cue is then on the window that
/// has the keyboard, and on no other. The real 30 s once, so the test takes about forty.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_re_enabled_field_shows_the_focus_cue_in_the_window_with_the_keyboard() {
    let session = session_that_unlocks_on_failure();
    // the tests that unplug outputs run before this one
    let _outputs = session.keep_outputs();
    while session.outputs().len() < 2 {
        session.create_output();
    }
    session.keyboard().key("Shift_L");
    let shell = locked_feature_shell(&session);
    let outputs = locked_outputs(&shell);
    assert!(outputs.len() >= 2, "two lock windows: {outputs:?}");
    assert_focus_follows_the_keyboard(&shell, &outputs);

    let grab = Grab::start(&["--greedy"]);
    let warnings = lock_fields(&shell, "keyboard");
    eventually("the lock windows to warn about the keyboard", || {
        warnings
            .iter()
            .any(|text| text.text().contains("another program has the keyboard"))
    });
    drop(grab);
    eventually("the warning to go", || {
        warnings.iter().all(|text| text.text().is_empty())
    });
    eventually("the focus cue on the window with the keyboard", || {
        let views = keyboard_and_focus(&shell, &outputs);
        views
            .iter()
            .filter(|view| view.2 == "field focused")
            .count()
            == 1
    });
    assert_focus_follows_the_keyboard(&shell, &outputs);

    refuse_five_times(&session, &shell);
    let retries = lock_fields(&shell, "retry");
    eventually("the wait to show", || {
        retries
            .iter()
            .any(|retry| retry.text().starts_with("try again in "))
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(45);
    while retries.iter().any(|retry| !retry.text().is_empty()) {
        assert!(
            std::time::Instant::now() < deadline,
            "the wait didn't end within 45 s"
        );
        pause(Duration::from_millis(500));
    }
    eventually("the focus cue on the window with the keyboard", || {
        let views = keyboard_and_focus(&shell, &outputs);
        views
            .iter()
            .filter(|view| view.2 == "field focused")
            .count()
            == 1
    });
    assert_focus_follows_the_keyboard(&shell, &outputs);

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// The lock service holds the sleep inhibitor until every lock window has drawn, so the platform
/// reports it: once per lock, on every output, after the windows' first frames. The service logs
/// it as a milestone in the shell's log, which the service-side tests can't reach.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_platform_reports_that_every_lock_window_drew() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = Shell::builder(LOCK_SHELL, repo("examples/features/lock"))
        .config_as_first_argument()
        .env("RUST_LOG", "info")
        .start();
    shell.wait_until_available("Lock");
    let log = shell.dir().join("shell.log");
    let drew = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches("every lock window has drawn")
            .count()
    };
    assert_eq!(drew(), 0);

    shell.call("lock", &[]);
    eventually("a lock window on every output", || {
        lock_windows(&shell) == session.outputs().len()
    });
    eventually("the report that every lock window drew", || drew() == 1);
    type_into_the_lock(&session, &shell);
    unlock(&session, &shell);
    assert_eq!(drew(), 1, "once per lock");
    assert!(shell.quit(), "the shell left with a failure");
}

/// The lock's milestones, in the shell's log: every lock, a relock on windows that were shown before included, logs its trigger, the compositor's lock and
/// the first frames of its lock windows with the time since it began; every unlock logs its
/// acceptance, and the compositor's unlock with the time since.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_lock_and_an_unlock_log_their_milestones_each_time() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = Shell::builder(LOCK_SHELL, repo("examples/features/lock"))
        .config_as_first_argument()
        .env("RUST_LOG", "info")
        .start();
    shell.wait_until_available("Lock");
    let log = shell.dir().join("shell.log");
    let count = |milestone: &str| {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(milestone))
            .count()
    };
    let timed = |milestone: &str| {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(milestone) && line.contains("elapsed_ms="))
            .count()
    };
    assert_eq!(count("lock began"), 0, "nothing at rest");

    for round in 1..=2 {
        shell.call("lock", &[]);
        eventually("a lock window on every output", || {
            lock_windows(&shell) == session.outputs().len()
        });
        eventually("the milestone that every lock window drew", || {
            timed("lock: every lock window has drawn") == round
        });
        assert_eq!(count("lock began"), round);
        assert_eq!(timed("lock: the compositor locked"), round);
        type_into_the_lock(&session, &shell);
        unlock(&session, &shell);
        eventually("the milestone of the compositor's unlock", || {
            timed("unlock: the compositor unlocked") == round
        });
        assert_eq!(count("unlock: a method accepted"), round);
        assert!(
            !std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains(PASSWORD),
            "the password is in the log"
        );
    }
    assert!(shell.quit(), "the shell left with a failure");
}

/// A password typed and not sent goes from the field after 10 s without an edit, and an edit
/// starts the wait again (the example lock window's rule, which every config's lock window
/// follows: docs/development/library-conventions.md). The real 10 s, so the test takes about
/// fifteen.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_unsent_password_goes_from_the_lock_field_after_ten_seconds_without_an_edit() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);
    let fields = lock_fields(&shell, "password");
    let typed = |text: &str| fields.iter().any(|field| field.value() == bullets(text));

    session.keyboard().chord("Ctrl+a");
    session.keyboard().type_text("abc");
    eventually("the field to show what was typed", || typed("abc"));
    let typed_at = std::time::Instant::now();
    pause(Duration::from_secs(5));
    // an edit starts the wait again
    session.keyboard().type_text("d");
    eventually("the edit to show", || typed("abcd"));
    let edited_at = std::time::Instant::now();
    pause(Duration::from_secs(4));
    assert!(
        typed("abcd"),
        "cleared {:?} after the first key and {:?} after the last",
        typed_at.elapsed(),
        edited_at.elapsed()
    );
    // 10 s after the last edit, within a margin
    let deadline = edited_at + Duration::from_secs(14);
    while !fields.iter().all(|field| field.value().is_empty()) {
        assert!(
            std::time::Instant::now() < deadline,
            "the unsent password stayed in the field"
        );
        pause(Duration::from_secs(1));
    }
    assert!(
        edited_at.elapsed() >= Duration::from_secs(9),
        "cleared {:?} after the last edit, before the 10 s",
        edited_at.elapsed()
    );

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A wrong password is the failed attempt of `Lock.answer-attempt`, which the lock window reads for
/// the reason, and it is gone from the next answer on: the right password unlocks.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_wrong_password_is_the_answers_failed_attempt_until_the_next_answer() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);
    let failures = lock_fields(&shell, "failure");
    let shows = |text: &str| failures.iter().any(|failure| failure.text() == text);

    session.keyboard().chord("Ctrl+a");
    session.keyboard().type_text("bad");
    session.keyboard().key("Return");
    eventually("the answer's attempt to fail as a wrong password", || {
        shows("wrong password")
    });

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// After five wrong passwords the service takes none for 30 s, the right one included, and the
/// lock window shows the wait (`Lock.retry-end`) and disables its field. A restarted shell takes the
/// lock over without the wait: the test unlocks that way instead of waiting out the 30 s.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn five_wrong_passwords_make_the_lock_window_show_a_wait_and_drop_the_next_password() {
    let session = session_that_unlocks_on_failure();
    let config = repo("examples/features/lock");
    let shell = locked_feature_shell(&session);
    refuse_five_times(&session, &shell);
    let retries = lock_fields(&shell, "retry");
    // the first frame of a count reads 0 s until the clock answers: only a non-zero wait counts
    let seconds = |retry: &atria_e2e::Locator| {
        retry
            .text()
            .strip_prefix("try again in ")?
            .strip_suffix(" s")?
            .parse::<u64>()
            .ok()
            .filter(|seconds| *seconds > 0)
    };
    let mut shown = 0;
    eventually("the wait to show", || {
        shown = retries.iter().find_map(seconds).unwrap_or(0);
        shown > 0
    });
    eventually("the wait to count down", || {
        retries
            .iter()
            .filter_map(seconds)
            .any(|seconds| seconds < shown)
    });

    // dropped, though it is right
    session.keyboard().chord("Ctrl+a");
    session.keyboard().type_text(PASSWORD);
    session.keyboard().key("Return");
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < until {
        assert!(
            lock_windows(&shell) > 0,
            "the right password unlocked during the wait"
        );
        pause(Duration::from_millis(100));
    }

    shell.kill();
    let shell = start(&config);
    eventually("the lock windows again", || lock_windows(&shell) > 0);
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A client that maps again every time it loses the keyboard wins against recreating the lock
/// surface, which is tried three times per lock: the lock windows then say so (`keyboard-elsewhere`)
/// and stay disabled, and the keyboard comes back to them when the client goes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_client_that_grabs_the_keyboard_on_every_map_is_reported_after_three_tries() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);

    let overlay = session.open_greedy_overlay("e2e-grab");
    let warnings = lock_fields(&shell, "keyboard");
    eventually("the lock windows to warn about the keyboard", || {
        warnings
            .iter()
            .any(|text| text.text().contains("another program has the keyboard"))
    });
    eventually("three tries and a last warning", || {
        warned_of_the_keyboard(&shell) >= 4
    });
    // the overlay's own thread learns of its enter after the platform has logged the lock
    // surface's leave, and under load it can be late
    eventually("the other client to have the keyboard", || {
        overlay.keyboard_focused()
    });
    assert_eq!(
        warned_of_the_keyboard(&shell),
        4,
        "three lock surfaces made again, then only the warning"
    );
    // the log line comes from the platform, ahead of the lock screen's update that the text shows
    eventually(
        "the warning to stay while the other client has the keyboard",
        || warnings.iter().any(|text| !text.text().is_empty()),
    );

    drop(overlay);
    eventually("the keyboard on a lock surface again", || {
        warnings.iter().all(|text| text.text().is_empty())
    });
    let fields = lock_fields(&shell, "password");
    eventually("a lock field to take keys again", || {
        session.keyboard().chord("Ctrl+a");
        session.keyboard().type_text("abc");
        fields.iter().any(|field| field.value() == bullets("abc"))
    });

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A controller's buttons and its wheel reach the handlers of the config's own windows, and while
/// the session is locked only the handlers of lock windows: a wheel that runs commands or a button
/// that kills a window is nobody's decision at the lock screen. A lock closes the wheel without
/// telling the config's windows. Needs the session's fakes (`headless fakes`), whose controllers
/// stand in for `/dev/input`.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_controller_reaches_the_lock_windows_only_while_the_session_is_locked() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = keys_shell();
    let counter = shell.window("test-lock-pad");
    expect(&counter).to_be_shown();
    shell.wait_until_available("Lock");
    let number = |id: &str| counter.id(id).text().parse::<u32>().unwrap_or(0);
    let pad = session.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the shell to see a controller", || {
        number("controllers") > 0
    });

    // not a shell key: `start` is a named button only
    pad.tap(PadButton::Start);
    eventually("the button to reach the window", || number("buttons") == 2);
    pad.press(PadButton::Guide);
    eventually("the wheel to open", || counter.id("wheel").text() == "open");
    expect(counter.id("wheels")).to_have_text("1");
    pad.release(PadButton::Guide);
    eventually("both guide events to reach the window", || {
        number("buttons") == 4
    });

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    // the lock closed the wheel; the window isn't told, which would run what the wheel selects
    eventually("the wheel to close", || {
        counter.id("wheel").text() == "closed"
    });
    let lock_field = |output: &str| shell.window(LOCKER).on_output(output).id("pad-presses");
    let outputs = locked_outputs(&shell);
    let lock_presses = || {
        outputs
            .iter()
            .map(|output| lock_field(output).text().parse::<u32>().unwrap_or(0))
            .sum::<u32>()
    };

    // the lock windows are hidden until now, and handled what came before
    let before = lock_presses();
    pad.tap(PadButton::Start);
    eventually("the lock window to get the button", || {
        lock_presses() == before + 2
    });
    // a press has been through the runtime by now: the other window's count didn't move
    assert_eq!(
        number("buttons"),
        4,
        "a window of the config's own got a button"
    );
    pad.press(PadButton::Guide);
    eventually("the lock window to get the guide button", || {
        lock_presses() == before + 3
    });
    // the long press takes 0.4 s to open the wheel
    let since = std::time::Instant::now();
    eventually("a long press' time to pass", || {
        since.elapsed() > Duration::from_millis(900)
    });
    assert_eq!(
        counter.id("wheel").text(),
        "closed",
        "the wheel opened while locked"
    );
    pad.release(PadButton::Guide);
    eventually("the lock window to get the release", || {
        lock_presses() == before + 4
    });
    assert_eq!(number("wheels"), 1, "the wheel's closing reached a window");

    unlock(&session, &shell);
    pad.tap(PadButton::Start);
    eventually("the button to reach the window again", || {
        number("buttons") == 6
    });
    assert!(shell.quit(), "the shell left with a failure");
}

/// A press that began before the lock and ends after it isn't a click on the shell's own window:
/// sway keeps the pointer on the client that asked for the lock until the first lock surface maps,
/// and the platform drops the pointer input of every window that isn't a lock window meanwhile.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_press_held_through_the_lock_isnt_a_click_on_the_shells_own_window() {
    let session = session_that_unlocks_on_failure();
    let (shell, bar) = keys_shell_with_bar();
    let count = bar.id("count");

    count.click();
    expect(bar.id("clicks")).to_have_text("1");

    count.hover();
    session.pointer().press(Button::Left);
    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    session.pointer().release(Button::Left);
    type_into_the_lock(&session, &shell);
    expect(bar.id("clicks")).to_have_text("1");

    unlock(&session, &shell);
    count.click();
    expect(bar.id("clicks")).to_have_text("2");
    assert!(shell.quit(), "the shell left with a failure");
}

/// Sets the fake backlight's brightness, a step of 0 to 400, and sends the uevent the kernel does:
/// what a brightness key does.
fn set_backlight(session: &Session, step: u32) {
    session.fakes().backlight().set("intel_backlight", step);
}

/// A service's event, other than the controller's, reaches the handlers of lock windows only while
/// the session is locked, and every window's again after the unlock (`Surfaces::notify`). The
/// brightness events stand for them all: the lock window counts them as a positive control, which
/// also shows the runtime has handled the event when the other window's count is read.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_service_event_reaches_only_the_lock_windows_while_locked() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = keys_shell();
    let lights = shell.window("test-lock-backlight").id("lights");
    let count = || lights.text().parse::<u32>().unwrap_or(0);
    shell.wait_until_available("Lock");
    shell.wait_until_available("Backlight");

    set_backlight(&session, 80);
    eventually("the window to get the brightness event", || count() == 1);

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    let locker_lights = |output: &str| {
        shell
            .window(LOCKER)
            .on_output(output)
            .id("lights")
            .text()
            .parse::<u32>()
            .unwrap_or(0)
    };
    let outputs = locked_outputs(&shell);
    let locker_total = || {
        outputs
            .iter()
            .map(|output| locker_lights(output))
            .sum::<u32>()
    };
    let before = locker_total();
    set_backlight(&session, 120);
    eventually("the lock window to get the brightness event", || {
        locker_total() > before
    });
    assert_eq!(count(), 1, "a window of the config's own got the event");

    type_into_the_lock(&session, &shell);
    unlock(&session, &shell);
    set_backlight(&session, 160);
    eventually("the window to get the event after the unlock", || {
        count() == 2
    });
    assert!(shell.quit(), "the shell left with a failure");
}

/// The scale of the lock window on `output`, in thousandths, 0 when it has none.
fn lock_scale(shell: &Shell, output: &str) -> u32 {
    shell
        .stats()
        .windows
        .into_iter()
        .find(|window| {
            window.namespace == LOCKER && window.shown && window.output.as_deref() == Some(output)
        })
        .map_or(0, |window| window.scale_milli)
}

/// An output's scale changing while the session is locked changes the lock window's too, and the
/// lock still takes the password.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_scale_change_while_locked_keeps_the_lock_taking_the_password() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);
    let output = session.outputs().remove(0);
    // the session's scale is whatever it was started with: change to the other one
    let started = lock_scale(&shell, &output);
    assert_matches!(
        started,
        1000 | 2000,
        "the output starts at scale 1 or 2, not {started}"
    );
    let (changed, scale) = if started == 2000 {
        (1000, "1")
    } else {
        (2000, "2")
    };

    let _kept = session.keep_outputs();
    session.swaymsg(&["output", &output, "scale", scale]);
    eventually("the lock window to follow the scale", || {
        lock_scale(&shell, &output) == changed
    });

    enter(&session, &shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// Slint doesn't focus a disabled field: the fields the wait after five wrong passwords disabled
/// take the keys again, without a click, when the wait is over, and so does the field of a lock
/// window made during the wait, which focuses itself when it is enabled (library-conventions.md,
/// "Lock windows"). The real 30 s, so the test takes about forty. It leaves the session with the
/// new output only, as the test of outputs does.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_lock_fields_take_keys_again_when_the_wait_after_wrong_passwords_ends() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);
    refuse_five_times(&session, &shell);
    let retries = lock_fields(&shell, "retry");
    eventually("the wait to show", || {
        retries
            .iter()
            .any(|retry| retry.text().starts_with("try again in "))
    });

    // a window made during the wait, with its field disabled like the others
    let leaving = session.outputs();
    session.swaymsg(&["create_output"]);
    eventually("a lock window on the new output", || {
        lock_windows(&shell) == leaving.len() + 1
    });
    let new = locked_outputs(&shell)
        .into_iter()
        .find(|output| !leaving.contains(output))
        .expect("the new output's lock window");
    let wait = shell.window(LOCKER).on_output(&new).id("retry");
    assert!(
        wait.text().starts_with("try again in "),
        "the new window shows the wait"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(45);
    while lock_fields(&shell, "retry")
        .iter()
        .any(|retry| !retry.text().is_empty())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the wait didn't end within 45 s"
        );
        pause(Duration::from_millis(500));
    }
    let fields: Vec<_> = leaving
        .iter()
        .map(|output| shell.window(LOCKER).on_output(output).id("password"))
        .collect();
    eventually(
        "a lock field that was there when the wait began to take keys after it",
        || {
            session.keyboard().chord("Ctrl+a");
            session.keyboard().type_text("abc");
            fields.iter().any(|field| field.value() == bullets("abc"))
        },
    );

    // the new window alone has the keyboard now
    for output in &leaving {
        session.swaymsg(&["output", output, "unplug"]);
    }
    eventually("the other lock windows gone", || {
        locked_outputs(&shell) == [new.clone()]
    });
    let field = shell.window(LOCKER).on_output(&new).id("password");
    eventually(
        "the lock window made during the wait to take keys after it",
        || {
            session.keyboard().chord("Ctrl+a");
            session.keyboard().type_text("abc");
            field.value() == bullets("abc")
        },
    );

    enter(&session, &shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// The only output goes away during the lock: the keyboard leaves with its lock surface, which is
/// no other client taking it, so no retake is spent and no warning shows, and the lock window the
/// next output gets takes the keys. It leaves the session with the new output only, as the test
/// above does.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_lock_that_loses_its_only_output_spends_no_retake_and_comes_back_with_the_output() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);
    let leaving = session.outputs();
    session.swaymsg(&["create_output"]);
    eventually("a lock window on the new output", || {
        lock_windows(&shell) == leaving.len() + 1
    });
    let new = locked_outputs(&shell)
        .into_iter()
        .find(|output| !leaving.contains(output))
        .expect("the new output's lock window");
    for output in &leaving {
        session.swaymsg(&["output", output, "unplug"]);
    }
    eventually("the other lock windows gone", || {
        locked_outputs(&shell) == [new.clone()]
    });

    session.swaymsg(&["output", &new, "unplug"]);
    eventually("the last lock window gone", || lock_windows(&shell) == 0);
    session.swaymsg(&["create_output"]);
    eventually("a lock window on the next output", || {
        lock_windows(&shell) == 1
    });
    assert_eq!(warned_of_the_keyboard(&shell), 0);
    type_into_the_lock(&session, &shell);
    assert_eq!(warned_of_the_keyboard(&shell), 0);

    enter(&session, &shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A SIGTERM ends the shell like a quit, but while the session is locked the exit is a failure:
/// systemd's `Restart=on-failure` restarts a failed unit and not a clean exit, and the restart
/// locks again. The test plays that unit: it starts the shell again when it left with a failure.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shell_ended_by_sigterm_while_locked_fails_and_its_restart_locks_again() {
    let session = session_that_unlocks_on_failure();
    let config = repo("examples/features/lock");
    drop(std::fs::remove_file(marker()));
    let outputs = session.outputs().len();
    let mut shell = start(&config);
    shell.wait_until_available("Lock");
    shell.call("lock", &[]);
    eventually("a lock window on every output", || {
        lock_windows(&shell) == outputs
    });

    let log = shell.dir().join("shell.log");
    let status = shell.terminate();
    assert!(
        !status.success(),
        "SIGTERM while locked ended with {status}: a restart on failure would not follow"
    );
    assert_eq!(status.code(), Some(1), "the status of `LockedAtExit`");
    let said = std::fs::read_to_string(log).unwrap_or_default();
    assert!(
        said.contains("stopped while the session is locked"),
        "the shell's reason for failing is in its log:\n{said}"
    );
    // the unit's rule: a failure is restarted
    shell = start(&config);
    eventually("the lock windows again", || lock_windows(&shell) == outputs);
    eventually("the milestone", || {
        std::fs::read_to_string(shell.dir().join("shell.log"))
            .unwrap_or_default()
            .contains("session locked again")
    });
    assert!(!abandoned(&session), "a lock window, not red");

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// Without a lock a SIGTERM is a clean exit, and a unit that restarts on failure leaves it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shell_ended_by_sigterm_while_unlocked_leaves_cleanly() {
    let _session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = start(&repo("examples/features/lock"));
    let status = shell.terminate();
    assert!(
        status.success(),
        "SIGTERM while unlocked ended with {status}"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_killed_lock_stays_locked_and_the_restarted_shell_takes_it_over() {
    let session = session_that_unlocks_on_failure();
    let config = repo("examples/features/lock");
    drop(std::fs::remove_file(marker()));
    let outputs = session.outputs().len();

    let shell = start(&config);
    shell.wait_until_available("Lock");
    shell.call("lock", &[]);
    eventually("a lock window on every output", || {
        lock_windows(&shell) == outputs
    });
    eventually("the marker", || marker().exists());
    assert!(!abandoned(&session), "a lock window, not red");

    // a clean exit isn't restarted, so while locked it is refused, with a way out
    match ipc::send(&Request::Quit) {
        Ok(Response::Error { hints, .. }) => assert!(!hints.is_empty(), "no hint"),
        other => panic!("quit while locked: {other:?}"),
    }
    assert_eq!(lock_windows(&shell), outputs, "the shell quit anyway");

    shell.kill();
    eventually("sway's abandoned-lock screen", || abandoned(&session));
    assert!(marker().exists(), "the marker outlives the shell");

    let shell = start(&config);
    eventually("the lock windows again", || lock_windows(&shell) == outputs);
    eventually("the lock screen instead of red", || !abandoned(&session));

    // a reload recreates the lock windows and keeps the lock
    let loads = shell.stats().config.loads;
    assert!(ipc::send(&Request::Reload).is_ok());
    eventually("the reload", || shell.stats().config.loads > loads);
    eventually("the lock windows after the reload", || {
        lock_windows(&shell) == outputs
    });
    assert!(marker().exists());

    // refused: the lock stays
    enter(&session, &shell, "bad");
    let first = locked_outputs(&shell).remove(0);
    expect(shell.window(LOCKER).on_output(&first).id("failure")).to_have_text("wrong password");
    assert_eq!(lock_windows(&shell), outputs, "a wrong password unlocked");
    assert!(marker().exists());

    // outputs come and go while locked: the lock follows them, and the keys reach a lock window
    // on the output that is left
    let leaving = session.outputs().remove(0);
    session.swaymsg(&["create_output"]);
    eventually("a lock window on the new output", || {
        lock_windows(&shell) == outputs + 1
    });
    session.swaymsg(&["output", &leaving, "unplug"]);
    eventually("the unplugged output's lock window gone", || {
        lock_windows(&shell) == outputs && !locked_outputs(&shell).contains(&leaving)
    });
    assert!(marker().exists());

    enter(&session, &shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    eventually("the marker's removal", || !marker().exists());
    assert!(!abandoned(&session));

    assert!(shell.quit(), "the shell left with a failure");
}

/// What the fake logind logged since its last `clear`.
fn logind_log(session: &Session) -> Vec<String> {
    session.fakes().logind().log()
}

/// The shell of `examples/features/lock`, with the service up and the fake logind's log empty
/// except for the sleep inhibitor the shell takes at its start.
fn feature_shell_unlocked(session: &Session) -> Shell {
    drop(std::fs::remove_file(marker()));
    session.fakes().logind().clear_log();
    let shell = start(&repo("examples/features/lock"));
    shell.wait_until_available("Lock");
    eventually("the shell's sleep inhibitor", || {
        logind_log(session)
            .iter()
            .any(|line| line == "Inhibit sleep atria delay")
    });
    shell
}

/// A config's lock entry is commonly `loginctl lock-session "$(loginctl show-user $USER -p Display
/// --value)"`. Run in the session it reaches the fake logind, never the machine's: the command
/// gets the session's private system bus, checked first, and the fake logged the calls.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn loginctl_lock_session_in_the_session_locks_the_shell() {
    // loginctl refuses any bus unless systemd is PID 1 (`sd_booted`), which the Nix build sandbox
    // isn't: the walks run on a machine that is
    if !std::path::Path::new("/run/systemd/system").exists() {
        eprintln!("skipped: loginctl needs a machine booted with systemd");
        return;
    }
    let session = session_that_unlocks_on_failure();
    let private = session.system_bus();
    assert_eq!(
        std::env::var("DBUS_SYSTEM_BUS_ADDRESS").as_deref(),
        Ok(private.as_str()),
        "the session gives its commands the private system bus"
    );
    let shell = feature_shell_unlocked(&session);
    let loginctl = |args: &[&str]| {
        let output = Command::new("loginctl")
            .args(args)
            .env("DBUS_SYSTEM_BUS_ADDRESS", &private)
            .output()
            .expect("loginctl on the path");
        assert!(
            output.status.success(),
            "loginctl {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    // the uid, not $USER: the Nix build sandbox sets no USER and has no name for its user
    let user =
        std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").expect("/proc/self"))
            .to_string();
    let display = loginctl(&["show-user", &user, "-p", "Display", "--value"]);
    loginctl(&["lock-session", &display]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    assert!(
        logind_log(&session)
            .iter()
            .any(|line| line == &format!("LockSession {display}")),
        "the fake logind took no LockSession: the call went elsewhere"
    );
    type_into_the_lock(&session, &shell);

    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A suspend holds until the lock's delay inhibitor is released, which the lock does once its
/// windows drew: the machine sleeps with the lock on screen. The resume leaves the session locked
/// and the shell takes the inhibitor again.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_suspend_holds_until_the_lock_drew_and_a_resume_takes_the_inhibitor_again() {
    let session = session_that_unlocks_on_failure();
    let shell = feature_shell_unlocked(&session);

    let suspend = session.fakes().logind().suspending();
    eventually("the suspend to go on", || suspend.is_done());
    assert!(suspend.result().is_some_and(|result| result.is_ok()));
    assert!(
        lock_windows(&shell) > 0,
        "the machine slept before the lock was on screen"
    );
    let lines = logind_log(&session);
    let at = |text: &str| {
        lines
            .iter()
            .position(|line| line.starts_with(text))
            .unwrap_or_else(|| panic!("{text} is not in {lines:?}"))
    };
    assert!(
        at("PrepareForSleep true") < at("inhibitor released sleep atria")
            && at("inhibitor released sleep atria") < at("the machine sleeps"),
        "{lines:?}"
    );

    session.fakes().logind().resume();
    eventually("the inhibitor taken again", || {
        logind_log(&session)
            .iter()
            .filter(|line| *line == "Inhibit sleep atria delay")
            .count()
            == 2
    });
    assert!(lock_windows(&shell) > 0, "the resume unlocked");
    // a password in the first second after a resume is dropped: the key that woke the machine
    pause(Duration::from_millis(1200));
    type_into_the_lock(&session, &shell);
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// `headless-grab`, ended with the test.
struct Grab(std::process::Child);

impl Grab {
    /// Starts it and returns once its surface is mapped.
    fn start(args: &[&str]) -> Self {
        use std::io::BufRead as _;
        let mut child = Command::new(env!("CARGO_BIN_EXE_headless-grab"))
            .args(args)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("headless-grab");
        let stdout = child.stdout.take().expect("its standard output");
        let mut line = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut line)
            .expect("its first line");
        assert!(line.starts_with("grabbing"), "{line:?}");
        Self(child)
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        // it may have ended already, then it's gone anyway
        self.0.kill().unwrap_or_default();
        self.0.wait().unwrap_or_default();
    }
}

/// `headless grab` during the lock takes the keyboard from the lock surface, which sway allows
/// (1.12's layer-focus bug): the lock notices and takes it back.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn headless_grab_during_a_lock_is_noticed_and_the_keyboard_comes_back() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);

    let grab = Grab::start(&[]);
    eventually(
        "the lock to notice that another client has the keyboard",
        || warned_of_the_keyboard(&shell) > 0,
    );
    let fields = lock_fields(&shell, "password");
    eventually("a lock field to take keys again", || {
        session.keyboard().chord("Ctrl+a");
        session.keyboard().type_text("abc");
        fields.iter().any(|field| field.value() == bullets("abc"))
    });

    drop(grab);
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// The greedy variant maps again each time it loses the keyboard: the lock gives up after three
/// tries and raises `keyboard-elsewhere`, which the lock windows show.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn headless_grab_greedy_during_a_lock_raises_keyboard_elsewhere() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);

    let grab = Grab::start(&["--greedy"]);
    let warnings = lock_fields(&shell, "keyboard");
    eventually("the lock windows to warn about the keyboard", || {
        warnings
            .iter()
            .any(|text| text.text().contains("another program has the keyboard"))
    });

    drop(grab);
    eventually("the keyboard on a lock surface again", || {
        warnings.iter().all(|text| text.text().is_empty())
    });
    let fields = lock_fields(&shell, "password");
    eventually("a lock field to take keys again", || {
        session.keyboard().chord("Ctrl+a");
        session.keyboard().type_text("abc");
        fields.iter().any(|field| field.value() == bullets("abc"))
    });
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

const DIALOG: &str = "test-polkit-dialog";

/// A request from the fake polkitd opens the example's dialog; a wrong answer is refused by the
/// fake helper and the right one (the fixed password) completes the request: polkitd's fake got the
/// helper's report and the agent's answer.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_polkit_request_opens_the_dialog_and_the_fixed_password_completes_it() {
    let session = session_that_unlocks_on_failure();
    session.fakes().polkit().clear_log();
    let shell = start(&repo("examples/features/polkit"));
    shell.wait_until_available("Polkit");
    eventually("the agent registered with polkitd", || {
        session
            .fakes()
            .polkit()
            .log()
            .iter()
            .any(|line| line.starts_with("RegisterAuthenticationAgent"))
    });

    let request = session.fakes().polkit().requesting(
        &PolkitRequest::new()
            .cookie("walk-1")
            .message("Authentication is needed to run `true' as the super user"),
    );
    let dialog = shell.window(DIALOG);
    let message = dialog.id("message");
    eventually("the dialog with the request's message", || {
        message.count() > 0 && message.text().contains("as the super user")
    });
    let prompt = dialog.id("prompt");
    eventually("the helper's question", || {
        prompt.text().contains("(prompt")
    });

    eventually("a wrong answer to be refused", || {
        session.keyboard().type_text("wrong");
        session.keyboard().key("Return");
        !prompt.text().contains("refused 0")
    });
    assert!(!request.is_done(), "a wrong answer ended the request");
    // the dialog reads the answer's attempt (`Polkit.answer-attempt`): failed, as a refusal
    let answer = dialog.id("answer");
    eventually("the answer's attempt to fail as a wrong password", || {
        answer.text().contains("wrong password")
    });
    assert!(
        !session
            .fakes()
            .polkit()
            .log()
            .iter()
            .any(|line| line.starts_with("AuthenticationAgentResponse2")),
        "polkitd heard of a success after a wrong answer"
    );

    eventually("the right answer to complete the request", || {
        if prompt.count() > 0 && prompt.text().contains("(prompt") {
            session.keyboard().type_text(PASSWORD);
            session.keyboard().key("Return");
        }
        request.is_done()
    });
    let log = session.fakes().polkit().log().join("\n");
    assert!(log.contains("AuthenticationAgentResponse2 walk-1"), "{log}");
    assert!(log.contains("answer walk-1: authorized"), "{log}");
    eventually("the dialog gone", || {
        !shell
            .window(DIALOG)
            .stats()
            .is_some_and(|stats| stats.shown)
    });
    assert!(shell.quit(), "the shell left with a failure");
}

/// A reload while a request waits for the answer: the agent holds the request and its helper, so
/// the new dialog shows the same one, the request doesn't end, and the password typed into the new
/// dialog completes it: polkitd's fake got the helper's report and the agent's answer.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_reload_while_a_polkit_request_waits_shows_the_dialog_again_and_the_answer_completes_it() {
    reload_while_a_polkit_request_waits("examples/features/polkit", DIALOG, "(prompt");
}

/// The same with the example shell's dialog, which cancels on Escape and the button and not in
/// `hidden`, which a reload runs.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_reload_while_a_polkit_request_waits_keeps_the_example_shells_request() {
    reload_while_a_polkit_request_waits("tests/e2e-shell", "atria-polkit", "assword");
}

fn reload_while_a_polkit_request_waits(config: &str, dialog_namespace: &str, question: &str) {
    let session = session_that_unlocks_on_failure();
    session.fakes().polkit().clear_log();
    let shell = start(&repo(config));
    shell.wait_until_available("Polkit");
    eventually("the agent registered with polkitd", || {
        session
            .fakes()
            .polkit()
            .log()
            .iter()
            .any(|line| line.starts_with("RegisterAuthenticationAgent"))
    });

    let request = session.fakes().polkit().requesting(
        &PolkitRequest::new()
            .cookie("reload-1")
            .message("Authentication is needed to reload"),
    );
    let dialog = shell.window(dialog_namespace);
    let message = dialog.id("message");
    let prompt = dialog.id("prompt");
    eventually("the dialog with the request's message", || {
        message.count() > 0 && message.text().contains("to reload")
    });
    eventually("the helper's question", || prompt.text().contains(question));

    shell.reload().expect("the reload");
    // the agent outlives the windows: the new dialog is the same request, still at the question
    expect(&dialog).to_be_shown();
    expect(dialog.id("message")).to_have_text("Authentication is needed to reload");
    eventually("the helper's question in the new dialog", || {
        prompt.count() > 0 && prompt.text().contains(question)
    });
    assert!(!request.is_done(), "the reload ended the request");

    expect(&dialog).to_have_keyboard();
    eventually("the right answer to complete the request", || {
        if prompt.count() > 0 && prompt.text().contains(question) {
            session.keyboard().type_text(PASSWORD);
            session.keyboard().key("Return");
        }
        request.is_done()
    });
    let log = session.fakes().polkit().log().join("\n");
    assert!(
        log.contains("AuthenticationAgentResponse2 reload-1"),
        "{log}"
    );
    assert!(log.contains("answer reload-1: authorized"), "{log}");
    eventually("the dialog gone", || {
        !shell
            .window(dialog_namespace)
            .stats()
            .is_some_and(|stats| stats.shown)
    });
    assert!(shell.quit(), "the shell left with a failure");
}

/// The end-to-end shell's lock screen: a lock window per output with the clock and a hint; a key
/// reveals the field of the window that has the keyboard, a click reveals the other's; a wrong
/// password shows its notice and the fixed password unlocks. The lock is made through the fake
/// logind, never the machine's.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_lock_reveals_its_field_by_a_key_or_a_click_and_the_fixed_password_unlocks() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    session.fakes().logind().clear_log();
    let shell = start(&repo("tests/e2e-shell"));
    shell.wait_until_available("Lock");
    session.fakes().logind().lock();
    eventually("a lock window on every output", || {
        lock_windows(&shell) == session.outputs().len()
    });
    let outputs = locked_outputs(&shell);
    let windows: Vec<_> = outputs
        .iter()
        .map(|output| shell.window(LOCKER).on_output(output))
        .collect();
    for window in &windows {
        expect(window.id("lock-hint")).to_be_visible();
    }

    // a key reveals the field of the window that has the keyboard, and only that one
    enter(&session, &shell, "wrong");
    eventually("the wrong password's notice", || {
        windows
            .iter()
            .any(|window| window.id("lock-status").value() == "wrong password")
    });
    let revealed: Vec<_> = windows
        .iter()
        .filter(|window| window.id("lock-hint").count() == 0)
        .collect();
    assert_eq!(revealed.len(), 1, "a key reveals one window's field");

    // a click reveals the other
    if let Some((window, output)) = windows
        .iter()
        .zip(&outputs)
        .find(|(window, _)| window.id("lock-hint").count() == 1)
    {
        let (left, top, width, height) = session.output_rect_of(output);
        shell
            .pointer()
            .move_to(left + width / 4, top + height * 3 / 4);
        shell.pointer().click();
        expect(window.id("lock-hint")).to_have_count(0);
    }

    enter(&session, &shell, PASSWORD);
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A paste into the lock screen's field gives nothing while the session is locked:
/// otherwise a clipboard that holds the user's password could be pasted into the unlock field by
/// whoever sits at the machine. The selected `x` is replaced by the next typed key only if the
/// paste did nothing.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_paste_into_the_lock_field_gives_nothing() {
    let session = session_that_unlocks_on_failure();
    let shell = locked_feature_shell(&session);
    let _selection = session.own_selection(
        &["text/plain;charset=utf-8"],
        "pasted-text",
        atria_e2e::Serves::Text,
    );
    let fields = lock_fields(&shell, "password");
    session.keyboard().chord("Ctrl+a");
    session.keyboard().chord("Ctrl+v");
    session.keyboard().type_text("q");
    eventually("the field to hold the typed key and no paste", || {
        fields.iter().any(|field| field.value() == bullets("q"))
    });
    assert!(
        fields
            .iter()
            .all(|field| field.value() != bullets("pasted-textq")),
        "the paste reached the lock field"
    );
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// The file lock-shell's fingerprint stack looks for: while it exists, the method accepts.
struct Accepting(std::path::PathBuf);

impl Accepting {
    fn new(session: &Session) -> Self {
        let path = session.runtime_dir().join("accept-atria-lock-fingerprint");
        drop(std::fs::remove_file(&path));
        Self(path)
    }

    fn allow(&self) {
        std::fs::write(&self.0, "").expect("the file the fingerprint stack looks for");
    }
}

impl Drop for Accepting {
    fn drop(&mut self) {
        drop(std::fs::remove_file(&self.0));
    }
}

/// The shell of `tests/configs/lock-methods`: the password and a passive fingerprint method.
fn methods_shell() -> Shell {
    drop(std::fs::remove_file(marker()));
    let shell = start(&repo("examples/lock-shell/tests/configs/lock-methods"));
    shell.wait_until_available("Lock");
    shell
}

/// What the lock windows say about the passive methods, one line for each window.
fn method_lines(shell: &Shell) -> Vec<String> {
    lock_fields(shell, "methods")
        .iter()
        .filter(|line| line.count() > 0)
        .map(atria_e2e::Locator::text)
        .collect()
}

/// Types a key now and then until `done`: a passive method starts again on activity, at least two
/// seconds after its last start.
fn type_until(session: &Session, what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(
            std::time::Instant::now() < deadline,
            "expected {what}, not within 20 s"
        );
        session.keyboard().type_text("x");
        pause(Duration::from_millis(250));
    }
}

/// The lock windows show the passive methods the settings set up, by their label and state, and
/// not the typed one; a method nothing accepts goes through its refusals to `exhausted`, and the
/// password still unlocks.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_lock_windows_show_the_passive_method_and_its_state_and_the_password_unlocks() {
    let session = session_that_unlocks_on_failure();
    let _accepting = Accepting::new(&session);
    let shell = methods_shell();
    shell.call("lock", &[]);
    eventually("a lock window on every output", || {
        lock_windows(&shell) == session.outputs().len()
    });
    eventually("the passive method on every window", || {
        let lines = method_lines(&shell);
        lines.len() == session.outputs().len()
            && lines.iter().all(|line| line.starts_with("Fingerprint "))
    });
    for window in lock_fields(&shell, "methods") {
        assert_eq!(window.count(), 1, "the password is no passive method");
    }
    type_until(&session, "the method to be exhausted", || {
        method_lines(&shell)
            .iter()
            .all(|line| line == "Fingerprint exhausted")
    });
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A passive method that accepts unlocks the session with nothing typed. The unlock follows the
/// lock so closely that no lock window is listed for long: the shell's log tells.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_passive_method_that_accepts_unlocks_the_session() {
    let session = session_that_unlocks_on_failure();
    let accepting = Accepting::new(&session);
    accepting.allow();
    drop(std::fs::remove_file(marker()));
    let shell = Shell::builder(
        LOCK_SHELL,
        repo("examples/lock-shell/tests/configs/lock-methods"),
    )
    .config_as_first_argument()
    .env("RUST_LOG", "info")
    .start();
    shell.wait_until_available("Lock");
    let log = shell.dir().join("shell.log");
    let says = |text: &str| {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .any(|line| line.contains(text))
    };
    shell.call("lock", &[]);
    eventually("a method to accept", || {
        says("unlock: a method accepted by=\"fingerprint\"")
    });
    eventually("the compositor's unlock", || {
        says("unlock: the compositor unlocked")
    });
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    eventually("the marker's removal", || !marker().exists());
    assert!(shell.quit(), "the shell left with a failure");
}

/// A reload while the session is locked leaves it locked: the lock windows come back, the
/// password unlocks, and the marker stays until it does.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_while_locked_keeps_the_lock_and_the_password_unlocks() {
    let session = session_that_unlocks_on_failure();
    let _accepting = Accepting::new(&session);
    let shell = methods_shell();
    shell.call("lock", &[]);
    eventually("a lock window on every output", || {
        lock_windows(&shell) == session.outputs().len()
    });
    type_into_the_lock(&session, &shell);

    shell.reload().expect("the reload");
    assert!(marker().exists(), "the lock left no marker");
    eventually("the lock windows on every output again", || {
        lock_windows(&shell) == session.outputs().len()
    });
    eventually("the passive method shown again", || {
        !method_lines(&shell).is_empty()
    });
    assert!(marker().exists(), "the reload dropped the marker");
    assert!(
        !abandoned(&session),
        "the session shows the abandoned lock's colour"
    );
    type_into_the_lock(&session, &shell);
    unlock(&session, &shell);
    eventually("the marker's removal", || !marker().exists());
    assert!(shell.quit(), "the shell left with a failure");
}

/// The passive methods run on through a reload: a method that accepts after it unlocks the
/// session without a password.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_while_locked_keeps_the_passive_methods_running() {
    let session = session_that_unlocks_on_failure();
    let accepting = Accepting::new(&session);
    let shell = methods_shell();
    shell.call("lock", &[]);
    eventually("a lock window on every output", || {
        lock_windows(&shell) == session.outputs().len()
    });
    shell.reload().expect("the reload");
    eventually("the lock windows on every output again", || {
        lock_windows(&shell) == session.outputs().len()
    });
    accepting.allow();
    type_until(&session, "the passive method to unlock", || {
        lock_windows(&shell) == 0
    });
    eventually("the marker's removal", || !marker().exists());
    assert!(shell.quit(), "the shell left with a failure");
}

/// What the lock windows drew so far, and what the services thread has used.
fn lock_activity(shell: &Shell) -> (u64, u64) {
    let stats = shell.stats();
    let drawn = stats
        .windows
        .iter()
        .filter(|window| window.namespace == LOCKER)
        .map(|window| window.frames.drawn)
        .sum();
    let services = stats
        .process
        .thread_cpu
        .iter()
        .filter(|thread| thread.name.starts_with("services"))
        .map(|thread| thread.cpu_us)
        .sum();
    (drawn, services)
}

/// While locked and with nothing going on, the shell sleeps: the lock windows draw the field's
/// blinking cursor and nothing else, and the services thread, with a passive method that is out
/// of tries, uses next to no CPU.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_locked_shell_with_nothing_going_on_sleeps() {
    const WINDOW: Duration = Duration::from_secs(10);
    let session = session_that_unlocks_on_failure();
    let _accepting = Accepting::new(&session);
    let shell = methods_shell();
    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    type_until(&session, "the method to be exhausted", || {
        method_lines(&shell)
            .iter()
            .all(|line| line == "Fingerprint exhausted")
    });
    // what the keys and the method's end left behind
    pause(Duration::from_secs(3));
    let (drawn, services) = lock_activity(&shell);
    pause(WINDOW);
    let (drawn_after, services_after) = lock_activity(&shell);
    let frames = drawn_after.saturating_sub(drawn);
    let services_us = services_after.saturating_sub(services);
    println!("locked and idle for {WINDOW:?}: {frames} frames, {services_us} us of services CPU");
    // the cursor blinks twice a second in each of the windows at most
    let windows = u64::try_from(lock_windows(&shell)).unwrap_or(1);
    assert!(
        frames <= 30 * windows,
        "{frames} frames in {WINDOW:?} while locked and idle"
    );
    assert!(
        services_us <= 50_000,
        "{services_us} us of services CPU in {WINDOW:?} while locked and idle"
    );
    unlock(&session, &shell);
    assert!(shell.quit(), "the shell left with a failure");
}

/// The lock and the unlock, for the windows that are not lock windows: the bar's demand is empty
/// while locked and its clock ticks again after the unlock; a service event reaches the lock
/// window and a `Logic` window but not the bar, and a controller's event only the lock window.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_lock_empties_the_bars_demand_and_its_clock_ticks_again_after_the_unlock() {
    let session = session_that_unlocks_on_failure();
    drop(std::fs::remove_file(marker()));
    let shell = start(&repo("examples/lock-shell/tests/configs/lock-demand"));
    let bar = shell.window("test-lock-demand-bar");
    expect(&bar).to_be_shown();
    shell.wait_until_available("Lock");
    shell.wait_until_available("Backlight");
    let number = |id: &str| bar.id(id).text().parse::<u32>().unwrap_or(0);
    let demands = || bar.stats().is_some_and(|stats| !stats.demand.is_empty());
    let pad = session.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the shell to see a controller", || {
        number("controllers") > 0
    });

    let seconds = bar.id("seconds");
    let first = seconds.text();
    eventually("the clock to tick", || seconds.text() != first);
    assert!(demands(), "the bar's clock asks nothing of the services");
    set_backlight(&session, 80);
    eventually("the bar and the Logic window to get the event", || {
        number("lights") == 1 && number("logic-lights") == 1
    });
    pad.tap(PadButton::Start);
    eventually("the bar and the Logic window to get the button", || {
        number("pads") == 2 && number("logic-pads") == 2
    });

    shell.call("lock", &[]);
    eventually("the lock windows", || lock_windows(&shell) > 0);
    eventually("the bar to count nothing while locked", || !demands());
    let outputs = locked_outputs(&shell);
    let locker = |id: &str| {
        outputs
            .iter()
            .map(|output| {
                shell
                    .window(LOCKER)
                    .on_output(output)
                    .id(id)
                    .text()
                    .parse::<u32>()
                    .unwrap_or(0)
            })
            .sum::<u32>()
    };
    let (lights, pads) = (locker("lock-lights"), locker("lock-pads"));
    set_backlight(&session, 120);
    eventually(
        "the lock window and the Logic window to get the event",
        || locker("lock-lights") > lights && number("logic-lights") == 2,
    );
    pad.tap(PadButton::Start);
    eventually("the lock window to get the button", || {
        locker("lock-pads") == pads + 2
    });
    // the runtime has handled both by now: the bar and the Logic window got neither
    assert_eq!(number("lights"), 1, "the bar got an event while locked");
    assert_eq!(number("pads"), 2, "the bar got a button while locked");
    assert_eq!(
        number("logic-pads"),
        2,
        "a Logic window got a button while locked"
    );

    type_into_the_lock(&session, &shell);
    unlock(&session, &shell);
    expect(&bar).to_be_shown();
    expect(bar.id("seconds")).to_be_visible();
    let after = seconds.text();
    eventually("the clock to tick after the unlock", || {
        seconds.text() != after
    });
    eventually("the bar to count again", demands);
    set_backlight(&session, 160);
    eventually("the bar to get the event after the unlock", || {
        number("lights") == 2
    });
    assert!(shell.quit(), "the shell left with a failure");
}

/// A reload while a request waits for the dialog's frame, which the compositor never gave: the
/// old dialog goes unpresented, so the agent starts no helper, and the new dialog's frame does:
/// the question comes after the compositor goes on, and the request is still the one asked.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_reload_before_the_dialog_drew_starts_the_helper_after_the_new_dialogs_frame() {
    let session = session_that_unlocks_on_failure();
    session.fakes().polkit().clear_log();
    let shell = start(&repo("examples/features/polkit"));
    shell.wait_until_available("Polkit");
    eventually("the agent registered with polkitd", || {
        session
            .fakes()
            .polkit()
            .log()
            .iter()
            .any(|line| line.starts_with("RegisterAuthenticationAgent"))
    });

    let frozen = session.freeze_compositor();
    let request = session.fakes().polkit().requesting(
        &PolkitRequest::new()
            .cookie("unpresented-1")
            .message("Authentication is needed to wait"),
    );
    let dialog = shell.window(DIALOG);
    let message = dialog.id("message");
    let prompt = dialog.id("prompt");
    eventually("the dialog with the request's message", || {
        message.count() > 0 && message.text().contains("to wait")
    });
    pause(Duration::from_millis(600));
    assert!(
        !prompt.text().contains("(prompt"),
        "the helper started before the dialog's frame"
    );

    let reload = std::thread::spawn(|| ipc::send(&Request::Reload));
    pause(Duration::from_millis(600));
    assert!(
        !prompt.text().contains("(prompt"),
        "the helper started for a dialog that a reload dropped"
    );
    drop(frozen);
    drop(reload.join());

    eventually("the helper's question after the new dialog's frame", || {
        prompt.count() > 0 && prompt.text().contains("(prompt")
    });
    assert!(!request.is_done(), "the reload ended the request");
    expect(&dialog).to_have_keyboard();
    eventually("the right answer to complete the request", || {
        if prompt.count() > 0 && prompt.text().contains("(prompt") {
            session.keyboard().type_text(PASSWORD);
            session.keyboard().key("Return");
        }
        request.is_done()
    });
    assert!(
        session
            .fakes()
            .polkit()
            .log()
            .join("\n")
            .contains("answer unpresented-1: authorized"),
        "polkitd's log"
    );
    assert!(shell.quit(), "the shell left with a failure");
}

/// Cytria's lock with a controller: cross is no Return that answers an empty password, which
/// the lock would count as a wrong one. A typed wrong password is counted, so the line that
/// shows a refusal is the one the test watches.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_cross_button_at_cytrias_lock_answers_nothing() {
    let session = session_that_unlocks_on_failure();
    assert_eq!(session.outputs().len(), 1, "the kit finds one lock window");
    drop(std::fs::remove_file(marker()));
    session.fakes().logind().clear_log();
    let shell = start(&repo("examples/cytria"));
    shell.wait_until_available("Lock");
    session.fakes().logind().lock();
    eventually("the lock window", || lock_windows(&shell) == 1);
    let window = shell.window(LOCKER);
    expect(&window).to_have_keyboard();
    let refused = window.label("Wrong password");
    assert_eq!(refused.count(), 0, "a refusal before any answer");

    let pad = session.fakes().pad();
    pad.plug(PadKind::Playstation);
    shell.wait_until_available("Pad");
    pad.tap(PadButton::Cross);
    pad.tap(PadButton::Circle);
    pad.tap(PadButton::Down);
    pause(Duration::from_secs(2));
    assert_eq!(refused.count(), 0, "a controller key answered the lock");

    // the lock shows a refusal where this test looks
    session.keyboard().type_text("bad");
    session.keyboard().key("Return");
    eventually("a wrong password to show", || refused.count() > 0);

    session.keyboard().chord("Ctrl+a");
    session.keyboard().type_text(PASSWORD);
    session.keyboard().key("Return");
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// A Return held after a typed password answers once: its repeats would each send an empty answer
/// that the lock counts as a wrong one, until it makes the user wait.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_held_return_at_cytrias_lock_sends_one_answer() {
    let session = session_that_unlocks_on_failure();
    assert_eq!(session.outputs().len(), 1, "the kit finds one lock window");
    drop(std::fs::remove_file(marker()));
    session.fakes().logind().clear_log();
    let shell = start(&repo("examples/cytria"));
    shell.wait_until_available("Lock");
    session.fakes().logind().lock();
    eventually("the lock window", || lock_windows(&shell) == 1);
    let window = shell.window(LOCKER);
    expect(&window).to_have_keyboard();

    session.keyboard().type_text("bad");
    session.keyboard().press("Return");
    eventually("the wrong password to show", || {
        window.label("Wrong password").count() > 0
    });
    // long enough for the repeats to have sent the free answers, if they send any
    pause(Duration::from_secs(4));
    session.keyboard().release("Return");

    // after five empty answers the lock makes the user wait, and the password wouldn't be taken
    session.keyboard().type_text(PASSWORD);
    session.keyboard().key("Return");
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// Cytria's lock warns while Caps Lock is on, and only then.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn cytrias_lock_warns_while_caps_lock_is_on() {
    let session = session_that_unlocks_on_failure();
    assert_eq!(session.outputs().len(), 1, "the kit finds one lock window");
    drop(std::fs::remove_file(marker()));
    session.fakes().logind().clear_log();
    let shell = start(&repo("examples/cytria"));
    shell.wait_until_available("Lock");
    session.fakes().logind().lock();
    eventually("the lock window", || lock_windows(&shell) == 1);
    let window = shell.window(LOCKER);
    expect(&window).to_have_keyboard();
    let warning = window.label("Caps Lock is on");
    assert_eq!(warning.count(), 0, "a warning with Caps Lock off");

    session.keyboard().key("Caps_Lock");
    eventually("the warning to show", || warning.count() > 0);
    session.keyboard().key("Caps_Lock");
    eventually("the warning to go", || warning.count() == 0);

    session.keyboard().type_text(PASSWORD);
    session.keyboard().key("Return");
    eventually("the lock windows gone", || lock_windows(&shell) == 0);
    assert!(shell.quit(), "the shell left with a failure");
}

/// Cytria's polkit dialog: a reader's touches add a pair of lines each, and the dialog shows the
/// latest failure once and the reader's cue in the card (the hint line, whose label is
/// `fingerprint`).
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn cytrias_polkit_dialog_shows_a_failed_touch_once() {
    let session = session_that_unlocks_on_failure();
    session.fakes().polkit().clear_log();
    let shell = start(&repo("examples/cytria"));
    shell.wait_until_available("Polkit");
    eventually("the agent registered with polkitd", || {
        session
            .fakes()
            .polkit()
            .log()
            .iter()
            .any(|line| line.starts_with("RegisterAuthenticationAgent"))
    });
    let request = session.fakes().polkit().requesting(
        &PolkitRequest::new()
            .cookie("walk-1")
            .message("Authentication is needed"),
    );
    let dialog = shell.window("atria-polkit");
    expect(&dialog).to_have_keyboard();
    let touch_failed = dialog.label("Failed to match fingerprint");
    let refused = dialog.label("Authentication failure");
    let cue = dialog.label("fingerprint");
    let field = dialog.role("text-input");
    eventually("a touched reader to be reported", || {
        if field.count() > 0 && field.value().is_empty() {
            session.keyboard().type_text(TOUCHES);
            session.keyboard().key("Return");
        }
        refused.count() > 0
    });
    pause(Duration::from_millis(500));
    assert_eq!(refused.count(), 1, "the latest failure once");
    assert_eq!(
        touch_failed.count(),
        0,
        "a failure that a later one replaced"
    );
    assert_eq!(cue.count(), 1, "the reader's cue in the card");
    assert_eq!(dialog.label("Place your finger on the reader").count(), 0);

    eventually("the right answer to complete the request", || {
        if field.count() > 0 && field.value().is_empty() {
            session.keyboard().type_text(PASSWORD);
            session.keyboard().key("Return");
        }
        request.is_done()
    });
    assert!(shell.quit(), "the shell left with a failure");
}

/// Cytria's polkit dialog names the program of a Nix store path, shows the command in a box of its
/// own, and tags the field "Administrator" for root.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn cytrias_polkit_dialog_shows_the_command_short_and_the_administrator() {
    let session = session_that_unlocks_on_failure();
    session.fakes().polkit().clear_log();
    let shell = start(&repo("examples/cytria"));
    shell.wait_until_available("Polkit");
    eventually("the agent registered with polkitd", || {
        session
            .fakes()
            .polkit()
            .log()
            .iter()
            .any(|line| line.starts_with("RegisterAuthenticationAgent"))
    });
    let request = session.fakes().polkit().requesting(
        &PolkitRequest::new()
            .cookie("walk-1")
            .message("Authentication is needed to run `true' as the super user")
            .detail("program", "/usr/bin/true")
            .detail(
                "command_line",
                "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-coreutils-9.5/bin/true --version",
            )
            .identity("unix-user:0"),
    );
    let dialog = shell.window("atria-polkit");
    eventually("the command", || {
        dialog.label("true --version").count() == 1
    });
    expect(dialog.label("Administrator")).to_have_count(1);
    assert_eq!(dialog.label("Program").count(), 0, "a program fact");
    assert_eq!(
        dialog.label("org.freedesktop.policykit.exec").count(),
        0,
        "the action id"
    );

    session.keyboard().key("Escape");
    eventually("the request refused", || request.is_done());
    assert!(shell.quit(), "the shell left with a failure");
}

/// A pinentry request as gpg-agent makes it, through `pinentry-atria`: the lines in order, which
/// the program reads while its `GETPIN` waits for an answer. It is a program of the package,
/// beside the test shell's binary.
fn pinentry_asking(lines: &[&str]) -> std::process::Child {
    let program = std::path::Path::new(LOCK_SHELL)
        .parent()
        .expect("the binary's directory")
        .join("pinentry-atria");
    let mut child = Command::new(program)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("running pinentry-atria");
    // the pipe stays open while the child lives, as gpg-agent keeps it
    let input = child.stdin.as_mut().expect("its standard input");
    for line in lines {
        writeln!(input, "{line}").expect("writing to pinentry-atria");
    }
    child
}

/// Cytria's pinentry dialog: gpg's 64-column lines join, a key's user ID and facts sit in a box, a
/// repeat prompt is a new passphrase, and a program that isn't gpg-agent gets a warning.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn cytrias_pinentry_dialog_joins_gpgs_lines_and_boxes_the_key() {
    let session = session_that_unlocks_on_failure();
    let shell = start(&repo("examples/cytria"));
    shell.wait_until_available("Pinentry");
    let dialog = shell.window("atria-pinentry");

    let mut unlock = pinentry_asking(&[
        "SETDESC Please enter the passphrase to unlock the%0AOpenPGP secret key:%0A\"Alice <alice@example.org>\"%0A4096-bit RSA key, ID 0123456789ABCDEF,%0Acreated 2024-01-01.",
        "SETPROMPT Passphrase:",
        "GETPIN",
    ]);
    eventually("the key's facts joined in one line", || {
        dialog
            .label("4096-bit RSA key, ID 0123456789ABCDEF, created 2024-01-01.")
            .count()
            == 1
    });
    expect(dialog.label("Alice <alice@example.org>")).to_have_count(1);
    expect(dialog.label("Unlock the key")).to_have_count(1);
    expect(dialog.label("Not asked by gpg-agent: be careful what you type")).to_have_count(1);
    session.keyboard().key("Escape");
    drop(unlock.kill());
    drop(unlock.wait());

    let mut repeat = pinentry_asking(&[
        "SETDESC Please enter the new passphrase",
        "SETPROMPT Passphrase:",
        "SETREPEAT Repeat:",
        "GETPIN",
    ]);
    eventually("the new passphrase's title", || {
        dialog.label("New passphrase").count() == 1
    });
    expect(dialog.label("Passphrase (repeat)").with_role("text-input")).to_have_count(1);
    session.keyboard().key("Escape");
    drop(repeat.kill());
    drop(repeat.wait());
    assert!(shell.quit(), "the shell left with a failure");
}
