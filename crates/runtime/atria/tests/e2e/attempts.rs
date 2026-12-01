//! The attempts of the services that report one for what they work out, read in a window of each
//! service's feature config: busy while it works, then the reason it failed.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use atria_e2e::{PadKind, Shell, eventually, eventually_within, expect, repo};
use atria_pinentry::{Ask, Mode, Reply, Secret, ToProgram, ToShell};

use super::{SHELL, copied_config, edit_shell_slint};

/// An expression the helper can't finish: `…` while it runs, then its reason (the time limit or
/// the helper's memory limit, whichever comes first), and an expression numbat refuses fails at
/// once with numbat's words.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_calculator_shows_its_attempt_busy_then_failed() {
    let shell = Shell::start(SHELL, repo("examples/features/calculator"));
    let calculator = shell.window("test-calculator");
    let answer = calculator.id("answer");
    calculator.id("expression").click();
    shell.keyboard().type_text("1 / 0");
    expect(answer.clone()).to_have_text("Division by zero");
    shell.keyboard().chord("Ctrl+a");
    shell.keyboard().type_text("sum(range(1, 1e9))");
    expect(answer.clone()).to_have_text("…");
    eventually("the attempt to fail", || {
        matches!(
            answer.text().as_str(),
            "took too long" | "the calculator stopped"
        )
    });
    shell.keyboard().chord("Ctrl+a");
    shell.keyboard().type_text("6 * 7");
    expect(answer).to_have_text("= 42");
}

/// A source that takes a moment is empty until it has its value, and one that can't be read stays
/// empty.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_source_is_empty_until_it_has_its_value_and_stays_empty_when_it_cant_be_read() {
    let shell = Shell::start(SHELL, repo("examples/features/sources"));
    let bar = shell.window("test-sources");
    expect(bar.id("value slow")).to_have_text("");
    expect(bar.id("value slow")).to_have_text("late");
    expect(bar.id("value missing")).to_have_text("");
}

/// A command shows `running` while it runs and then how it ended, an exit code being data; an
/// empty one fails its attempt and says why.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_run_shows_running_then_its_exit_code_and_an_empty_one_says_why_it_failed() {
    let shell = Shell::start(SHELL, repo("examples/features/sources"));
    let bar = shell.window("test-sources");
    expect(bar.id("run")).to_have_text("click: run");
    bar.id("run").click();
    expect(bar.id("run")).to_have_text("running");
    expect(bar.id("run")).to_have_text("run: exit 3, out, not found");
    bar.id("run nothing").click();
    expect(bar.id("run nothing")).to_have_text("run nothing failed: the command is empty");
}

/// An item's menu is empty until it has been read and has its entries after, from the tray's
/// state, with no ask to the service.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_trays_menu_has_its_entries_once_the_menu_has_been_read() {
    let shell = Shell::start(SHELL, repo("examples/features/tray"));
    let panel = shell.window("test-tray");
    panel.wait_until_listed();
    shell.wait_until_available("Tray");
    expect(panel.id("menu state Fake Chat")).to_have_text("menu: read");
    expect(panel.id("menu state Fake Sync")).to_have_text("menu: read");
}

/// The sensors are read once their section draws, and a signal to a process that ended fails its
/// attempt `not-found` with no signal sent.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_signal_to_an_ended_process_says_why_and_the_sensors_are_read() {
    let shell = Shell::start(SHELL, repo("examples/features/system"));
    let panel = shell.window("test-system");
    panel.wait_until_listed();
    expect(panel.id("cpu sensors")).to_have_text("cpu sensors: read");
    expect(panel.id("signal error")).to_be_absent();
    panel
        .role("button")
        .with_label("signal an ended process")
        .click();
    expect(panel.id("signal error")).to_have_text("the process has ended");
}

/// `System.disk("/")` is read in a window: empty until the first read, then a share of a
/// filesystem with a size.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_root_disk_is_read_and_has_a_share_used() {
    let shell = Shell::start(SHELL, repo("examples/features/system"));
    let panel = shell.window("test-system");
    panel.wait_until_listed();
    let root = panel.id("disk root");
    eventually("the disk to be read", || {
        let text = root.text();
        text.strip_prefix("/ ")
            .and_then(|rest| rest.strip_suffix(" %"))
            .is_some_and(|share| share.parse::<u32>().is_ok())
    });
}

/// A device that doesn't answer shows `connecting…` while BlueZ tries, then why the attempt
/// failed: `set-connected-attempt` read in a panel's row.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_device_out_of_range_shows_connecting_then_out_of_reach() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    shell.opens(&panel, || shell.call("panel", &["bluetooth"]));

    // the fake speaker is paired and out of range: connecting times out
    let speaker = "00:1A:7D:DA:71:13/00:0D:18:A1:B2:C3";
    let state = panel.id(&format!("bluetooth/state/{speaker}"));
    expect(state.clone()).to_have_text("Living Room Speaker, paired");
    panel.id(&format!("bluetooth/connect/{speaker}")).activate();
    expect(state.clone()).to_have_text("Living Room Speaker, paired, connecting…");
    // BlueZ tries twice, each page timeout 2.5 s in the fake
    eventually_within(Duration::from_secs(15), "the attempt to fail", || {
        state.text() == "Living Room Speaker, paired, out of reach"
    });
}

/// The pinentry program's side of the socket: what it says is a line of JSON.
struct Program {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Program {
    fn connect() -> Self {
        let socket = atria_ipc::runtime_dir()
            .expect("the session's runtime directory")
            .join("pinentry.sock");
        let mut stream = None;
        eventually("the shell to listen for the pinentry program", || {
            stream = UnixStream::connect(&socket).ok();
            stream.is_some()
        });
        let writer = stream.expect("a connection");
        writer
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("a read timeout");
        let reader = BufReader::new(writer.try_clone().expect("a second handle"));
        let mut program = Self { reader, writer };
        program.send(&ToShell::Hello);
        assert_eq!(program.receive(), ToProgram::Welcome);
        program
    }

    fn send(&mut self, message: &ToShell) {
        let line = serde_json::to_string(message).expect("a line");
        writeln!(self.writer, "{line}").expect("the shell takes the line");
    }

    fn receive(&mut self) -> ToProgram {
        let mut line = String::new();
        self.reader
            .read_line(&mut line)
            .expect("a line from the shell");
        serde_json::from_str(&line).expect("a message")
    }

    fn ask(&mut self, error: &str) {
        self.send(&ToShell::Ask(Box::new(Ask {
            mode: Some(Mode::Pin),
            title: "Unlock the key".into(),
            prompt: "Passphrase:".into(),
            error: error.into(),
            ..Ask::default()
        })));
    }
}

/// A passphrase gpg-agent refuses is `checking…` while it checks it, in the dialog that stays
/// shown, and gpg-agent's words (the new request's `error`) once it asks again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_refused_passphrase_shows_checking_and_then_gpg_agents_words() {
    let shell = Shell::start(SHELL, repo("examples/features/pinentry"));
    shell.wait_until_available("Pinentry");
    let mut program = Program::connect();
    program.ask("");
    let dialog = shell.window("atria-pinentry");
    expect(dialog.id("armed")).to_have_text("ready");
    expect(dialog.id("error")).to_be_absent();

    shell.keyboard().type_text("wrong");
    shell.keyboard().key("Return");
    assert_eq!(
        program.receive(),
        ToProgram::Answer(Reply::Pin {
            pin: Secret::from("wrong"),
            repeated: false
        })
    );
    expect(dialog.id("error")).to_have_text("checking…");

    // the answered request stays shown while gpg-agent checks: the dialog doesn't hide
    expect(&dialog).to_be_shown();
    program.ask("Bad Passphrase (try 2 of 3)");
    expect(dialog.id("error")).to_have_text("Bad Passphrase (try 2 of 3)");
    expect(dialog.id("armed")).to_have_text("ready");
    shell.keyboard().type_text("right");
    shell.keyboard().key("Return");
    assert_eq!(
        program.receive(),
        ToProgram::Answer(Reply::Pin {
            pin: Secret::from("right"),
            repeated: false
        })
    );
    drop(program);
    expect(dialog.id("error")).to_be_absent();
}

/// The grab takes the controller, which the fake reports.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_pads_grab_takes_the_controller() {
    let shell = Shell::start(SHELL, repo("examples/features/pad"));
    let panel = shell.window("test-pad");
    panel.wait_until_listed();
    shell.wait_until_available("Pad");
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);
    panel.role("button").with_label("grab").click();
    eventually("the controller to be grabbed", || {
        pad.status().contains("grabbed=true")
    });
}

/// A placed `PadGrab` grabs again after a reload, and a reload whose config no longer places it
/// gives the controller back: the grab follows the element, not a flag the old window set.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_grab_follows_the_placed_element_across_a_reload() {
    let config = copied_config("crates/runtime/atria/tests/e2e/pad-grab");
    let shell = Shell::start(SHELL, config.path());
    shell.wait_until_available("Pad");
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the controller to be grabbed", || {
        pad.status().contains("grabbed=true")
    });

    shell.reload().unwrap();
    eventually("the controller to be grabbed after the reload", || {
        pad.status().contains("grabbed=true")
    });

    edit_shell_slint(config.path(), "PadGrab { }", "");
    shell.reload().unwrap();
    eventually("the controller to be given back", || {
        pad.status().contains("grabbed=false")
    });
}

/// A save before there is a still fails `not-ready`, a capture is `done` once the compositor gave
/// it, and the save after it is `done` with where the file went.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_save_fails_without_a_still_and_a_capture_and_a_save_end_done() {
    let shell = Shell::start(SHELL, repo("examples/features/capture"));
    let panel = shell.window("test-capture");
    panel.wait_until_listed();
    shell.wait_until_available("Capture");
    panel.role("button").with_label("save").click();
    expect(panel.id("save attempt")).to_have_text("save failed: there is no still");
    panel
        .role("button")
        .with_label("capture HEADLESS-1")
        .click();
    expect(panel.id("capture attempt")).to_have_text("capture done");
    panel.role("button").with_label("save").click();
    expect(panel.id("save attempt")).to_have_text("save done: /tmp/atria-capture-test.png");
}

/// A test with nothing staged fails `invalid`, and with a change staged it is `done`.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_test_of_outputs_fails_with_nothing_staged_and_is_done_with_a_change() {
    let shell = Shell::start(SHELL, repo("examples/features/outputs"));
    let panel = shell.window("test-outputs");
    panel.wait_until_listed();
    shell.wait_until_available("Outputs");
    expect(panel.id("test attempt")).to_have_text("");
    panel.role("button").with_label("test").click();
    eventually("the test to fail", || {
        panel.id("test attempt").text().starts_with("test failed: ")
    });
    panel
        .role("button")
        .with_label("scale 1 HEADLESS-1")
        .click();
    panel.role("button").with_label("test").click();
    expect(panel.id("test attempt")).to_have_text("test done");
    panel.role("button").with_label("discard").click();
}
