//! End-to-end tests: the shell in the headless session, found through Slint and driven through the
//! compositor (docs/testing.md, "End-to-end tests"). Ignored elsewhere, since they start a shell
//! and type into the session they run in, which must be a headless one:
//! `headless -n NAME run cargo test -p atria --test e2e -- --ignored`.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::assert_matches;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use atria_e2e::{
    BatteryState, Button, Direction, PadButton, PadKind, Session, Shell, TextField, eventually,
    expect, repo,
};

const SHELL: &str = env!("CARGO_BIN_EXE_atria");

// Local timing budgets (`Shell::budget`), set from debug builds in a quiet headless session with a
// factor of 5 to 20 of headroom; `ATRIA_TEST_TIMING=report` only prints them. Measured: calculator
// 3 to 6 ms, OSD 27 to 32 ms, a key step 1 ms (polled every 20 ms). Under 24 busy loops the shell's
// own work stretches, so the budgets leave room for that: the bar's first frame 486 to 542 ms and
// 1.2 to 8 s; the panel's first open 126 to 156 ms and 257 to 2005 ms, and again 2 to 7 ms and 6 to
// 28 ms; a popup 93 to 124 ms (218 once) and 300 to 920 ms, of which `notify-send` is 4 to 8 ms and
// 16 to 60 ms.
const CALCULATOR_OPENS: Duration = Duration::from_millis(60);
const OSD_OPENS: Duration = Duration::from_millis(250);
const PANEL_OPENS_FIRST: Duration = Duration::from_millis(750);
const PANEL_OPENS_AGAIN: Duration = Duration::from_millis(60);
const POPUP_OPENS: Duration = Duration::from_millis(400);
const KEY_NAVIGATION_STEP: Duration = Duration::from_millis(100);

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_calculator_copies_its_answer() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let calculator = shell.window("atria-calculator");
    // an open before the deferred half of the config has compiled waits for it
    calculator.wait_until_listed();
    let opened = shell.opens(&calculator, || shell.call("calculator", &[]));
    shell.budget("the calculator opens", opened, CALCULATOR_OPENS);
    expect(&calculator).to_have_keyboard();
    shell.keyboard().type_text("6 * 7");
    expect(calculator.id("answer")).to_have_text("= 42");
    shell.keyboard().key("Return");
    expect(&calculator).to_be_hidden();
    assert_eq!(shell.clipboard(), "42");
}

/// `ATRIA_TEST_PAUSE=1` holds a failed test at the panic until Enter, with its shell still up.
/// This runs the test below in a process of its own, with a pipe for stdin.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_failing_test_waits_for_enter_with_its_shell_up() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::process::Stdio;
    use std::sync::mpsc;

    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "pause_subject",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("ATRIA_TEST_PAUSE", "1")
        .env("E2E_PAUSE_SUBJECT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the subject");
    let lines = BufReader::new(child.stderr.take().expect("stderr")).lines();
    let (sent, seen) = mpsc::channel();
    std::thread::spawn(move || {
        for line in lines.map_while(Result::ok) {
            if sent.send(line).is_err() {
                break;
            }
        }
    });
    let mut said = String::new();
    let paused = loop {
        match seen.recv_timeout(Duration::from_secs(60)) {
            Ok(line) => {
                said.push_str(&line);
                said.push('\n');
                if line == "Enter resumes" {
                    break true;
                }
            }
            Err(_) => break false,
        }
    };
    let version = Command::new(SHELL).args(["msg", "version"]).output();
    let up = version.is_ok_and(|output| output.status.success());
    // resume before asserting, so a failure here does not leave the subject waiting
    drop(child.stdin.take().map(|mut stdin| stdin.write_all(b"\n")));
    let status = child.wait().expect("the subject ends");
    assert!(paused, "no pause note: {said}");
    assert!(said.contains("deliberate failure"), "{said}");
    assert!(said.contains("headless -n "), "{said}");
    assert!(up, "the shell was gone while the test was paused");
    assert!(!status.success(), "the subject should fail: {said}");
}

/// What the test above fails on purpose; nothing without its variable.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn pause_subject() {
    if std::env::var_os("E2E_PAUSE_SUBJECT").is_none() {
        return;
    }
    let _shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    panic!("deliberate failure");
}

/// The IPC's version request and error codes reach a client of the running shell: the CLI by its
/// output and exit codes, the wire by `code`.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_shell_answers_its_version_and_codes_its_errors() {
    use atria_ipc::{self as ipc, ErrorCode, PROTOCOL, Request, Response};

    let _shell = Shell::start(SHELL, repo(RELOAD));
    let run = |args: &[&str]| {
        let output = Command::new(SHELL)
            .arg("msg")
            .args(args)
            .output()
            .expect("atria msg");
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (code, said, _) = run(&["version"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        said.trim(),
        format!("{} (protocol {PROTOCOL})", env!("CARGO_PKG_VERSION"))
    );
    let (code, _, said) = run(&["call", "no-such-handler"]);
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("no IPC handler"), "{said}");

    let refused = |request: Request| match ipc::send(&request).expect("an answer") {
        Response::Error { code, .. } => code,
        other => panic!("expected an error, got {other:?}"),
    };
    assert_eq!(
        refused(Request::Call {
            name: "no-such-handler".into(),
            args: vec![],
            wait: false,
        }),
        ErrorCode::UnknownHandler
    );
    assert_eq!(
        refused(Request::Show {
            namespace: "no-such-window".into(),
            argument: String::new(),
            output: None,
        }),
        ErrorCode::NotFound
    );
    assert_eq!(
        refused(Request::Call {
            name: "bump".into(),
            args: vec!["extra".into()],
            wait: false,
        }),
        ErrorCode::BadArguments
    );
}

/// The virtual devices persist between calls: typing and chords neither recreate the pointer,
/// which would have left the window, nor drop or add a character.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn typed_text_arrives_exactly_and_the_pointer_stays() {
    let shell = Shell::start(SHELL, repo("examples/features/calculator"));
    let calculator = shell.window("test-calculator");
    let expression = calculator.id("expression");
    // the field has the focus from its window's init, and clicking it keeps that
    expression.click();
    let pointer = calculator.stats().and_then(|window| window.pointer);
    assert!(pointer.is_some(), "the click left the window");
    // select what was there, which typing replaces
    shell.keyboard().chord("Ctrl+a");
    shell.keyboard().type_text("6 * 7");
    expect(expression.clone()).to_have_text("6 * 7");
    shell.keyboard().chord("Ctrl+a");
    shell.keyboard().type_text("(1 + 2) * 3 = A");
    expect(expression.clone()).to_have_text("(1 + 2) * 3 = A");
    assert_eq!(
        calculator.stats().and_then(|window| window.pointer),
        pointer
    );
}

/// A desktop entry whose `Exec` runs `command`.
fn desktop_entry(dir: &Path, file: &str, name: &str, command: &str) {
    let content = format!("[Desktop Entry]\nType=Application\nName={name}\nExec={command}\n");
    fs::write(dir.join(file), content).unwrap();
}

/// Applications of the test's own in a data directory the shell reads: `(file, name)` pairs whose
/// `Exec` touches a file named after the entry in the returned directory.
fn applications(entries: &[(&str, &str)]) -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    let dir = data.path().join("applications");
    fs::create_dir(&dir).unwrap();
    for (file, name) in entries {
        let marker = marker(&data, file);
        desktop_entry(&dir, file, name, &format!("touch {}", marker.display()));
    }
    data
}

/// The file the entry `file` of [`applications`] touches when it starts.
fn marker(data: &tempfile::TempDir, file: &str) -> std::path::PathBuf {
    data.path().join(file.trim_end_matches(".desktop"))
}

/// The shell of `config`, with the applications of `data` in its `XDG_DATA_DIRS`.
fn start_in(config: &Path, data: &tempfile::TempDir) -> Shell {
    Shell::builder(SHELL, config)
        .env("XDG_DATA_DIRS", data.path().to_string_lossy())
        .start()
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_application_picker_launches_the_match() {
    let data = applications(&[
        ("e2e-marker.desktop", "Marker Maker"),
        ("e2e-decoy.desktop", "Decoy Dancer"),
    ]);
    let marker = marker(&data, "e2e-marker.desktop");
    let shell = start_in(&repo("tests/e2e-shell"), &data);
    let picker = shell.window("atria-applications");
    shell.call("applications", &[]);
    expect(&picker).to_be_shown();
    expect(&picker).to_have_keyboard();
    shell.keyboard().type_text("marker");
    expect(picker.id("application-e2e-marker.desktop")).to_have_text("Marker Maker");
    expect(picker.id("application-e2e-decoy.desktop")).to_be_absent();
    shell.keyboard().key("Return");
    eventually("the launched application to leave its marker", || {
        marker.exists()
    });
    expect(&picker).to_be_hidden();
}

/// A launch asks the window that called for an xdg-activation token, which sway issues, and the
/// application finds it in its environment. The environment the shell itself runs in
/// carries none, so a token in the file is the one the launch made.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_launched_application_gets_an_activation_token() {
    let data = tempfile::tempdir().unwrap();
    let dir = data.path().join("applications");
    fs::create_dir(&dir).unwrap();
    let token = data.path().join("token");
    let script = data.path().join("take-token");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$XDG_ACTIVATION_TOKEN|$DESKTOP_STARTUP_ID\" > {0}.part\nmv {0}.part {0}\n",
            token.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    desktop_entry(
        &dir,
        "e2e-token.desktop",
        "Token Taker",
        &script.to_string_lossy(),
    );
    let shell = start_in(&repo("tests/e2e-shell"), &data);
    let picker = shell.window("atria-applications");
    shell.call("applications", &[]);
    expect(&picker).to_be_shown();
    expect(&picker).to_have_keyboard();
    shell.keyboard().type_text("token");
    expect(picker.id("application-e2e-token.desktop")).to_have_text("Token Taker");
    shell.keyboard().key("Return");
    eventually("the launched application to write its token", || {
        token.exists()
    });
    let written = fs::read_to_string(&token).unwrap();
    let (activation, startup) = written.trim().split_once('|').unwrap();
    assert!(
        !activation.is_empty(),
        "no XDG_ACTIVATION_TOKEN: {written:?}"
    );
    assert_eq!(activation, startup, "DESKTOP_STARTUP_ID differs");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_application_pickers_arrows_move_the_selection_and_return_launches_it() {
    const NAMES: [&str; 3] = ["alpha", "bravo", "charlie"];
    let files = NAMES.map(|name| format!("e2e-pick-{name}.desktop"));
    let entries: Vec<(&str, String)> = files
        .iter()
        .zip(NAMES)
        .map(|(file, name)| (file.as_str(), format!("Pick {name}")))
        .collect();
    let entries: Vec<(&str, &str)> = entries
        .iter()
        .map(|(file, name)| (*file, name.as_str()))
        .collect();
    let data = applications(&entries);
    let marker = |name: &str| marker(&data, &format!("e2e-pick-{name}.desktop"));

    let shell = start_in(&repo("tests/e2e-shell"), &data);
    let picker = shell.window("atria-applications");
    shell.call("applications", &[]);
    expect(&picker).to_be_shown();
    expect(&picker).to_have_keyboard();
    shell.keyboard().type_text("pick");
    let row = |name: &str| picker.id(&format!("application-e2e-pick-{name}.desktop"));
    for name in NAMES {
        expect(row(name)).to_be_visible();
    }
    let selected = |name: &str| row(name).element().description == "selected";

    // the rows match equally, so the picker's order is read from the layout
    let mut order = NAMES;
    order.sort_by(|a, b| row(a).element().y.total_cmp(&row(b).element().y));
    assert!(selected(order[0]));

    // down, down, up: the second row
    shell.keyboard().key("Down");
    shell.keyboard().key("Down");
    shell.keyboard().key("Up");
    eventually("the second row to be selected", || selected(order[1]));
    assert!(!selected(order[0]) && !selected(order[2]));
    shell.keyboard().key("Return");
    eventually("the second row's application to leave its marker", || {
        marker(order[1]).exists()
    });
    expect(&picker).to_be_hidden();
    assert!(!marker(order[0]).exists() && !marker(order[2]).exists());
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_search_in_the_application_picker_reads_the_applications_only_while_it_is_shown() {
    const READ: &str = "Applications.search";
    // what a window counts of the global, comma-joined, as it settles
    let counts_search = |fields: &atria_e2e::Fields| {
        fields.get("global").and_then(serde_json::Value::as_str) == Some("Applications")
            && fields
                .get("reads")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|reads| reads.split(',').any(|read| read == READ))
    };
    let data = applications(&[("e2e-marker.desktop", "Marker Maker")]);
    let shell = start_in(&repo("tests/e2e-shell"), &data);
    let picker = shell.window("atria-applications");
    assert!(
        !demand_of(&shell, "Applications")
            .iter()
            .any(|read| read == "search")
    );
    let mark = shell.events().mark();
    shell.call("applications", &[]);
    expect(&picker).to_be_shown();
    expect(picker.id("application-e2e-marker.desktop")).to_have_text("Marker Maker");
    // the rows show from the data the call's hold got, before the window's second frame counts
    // the search it asks: the count is waited for, not read at the first row
    let counted = mark.wait_for_with("window_counted", counts_search);
    assert!(
        demand_of(&shell, "Applications")
            .iter()
            .any(|read| read == "search")
    );
    shell.hide("atria-applications");
    expect(&picker).to_be_hidden();
    counted.mark().wait_for_with("window_counted", |fields| {
        fields.get("global").and_then(serde_json::Value::as_str) == Some("Applications")
            && !counts_search(fields)
    });
    assert!(
        !demand_of(&shell, "Applications")
            .iter()
            .any(|read| read == "search")
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_guard_on_a_protocol_globals_availability_holds_and_the_data_read_inside_it_counts() {
    let shell = Shell::start(SHELL, repo("examples/features/protocol-availability"));
    let probe = shell.window("test-protocol-availability");
    expect(&probe).to_be_shown();
    // the read inside the guard wants the list, and the windows listed are the ones of the session
    expect(probe.id("windows")).to_be_visible();
    eventually("the list inside the guard to count", || {
        demand_of(&shell, "Capture")
            .iter()
            .any(|read| read == "windows")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn shapes_answer_path_commands_that_follow_the_config() {
    let shell = Shell::start(SHELL, repo("examples/features/shapes"));
    let window = shell.window("test-shapes");
    expect(window.id("ring")).to_have_text("M 40 8 A 32 32 0 0 1 72 40");
    expect(window.id("line")).to_have_text("M 0 38.4 L 40 19.2 L 80 28.8 L 120 4.8 L 160 36");

    window.role("button").with_label("advance").click();
    expect(window.id("ring")).to_have_text("M 40 8 A 32 32 0 0 1 40 72");
    expect(window.id("line")).to_have_text("M 0 38.4 L 40 19.2 L 80 28.8 L 120 4.8 L 160 24");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_launchers_arrows_move_the_selection_and_return_activates_the_window() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let launcher = shell.window("atria-launcher");
    launcher.wait_until_listed();
    // the list is sorted by application id; one at a time, as clients mapping together could
    // reach sway in either order
    let focused = |title: &str| {
        eventually(&format!("{title} to be focused"), || {
            session.focused_window().as_deref() == Some(title)
        });
    };
    let _a = session.open_window_as("e2e-launch-a", "launch a");
    focused("launch a");
    let _b = session.open_window_as("e2e-launch-b", "launch b");
    focused("launch b");
    let _c = session.open_window_as("e2e-launch-c", "launch c");
    focused("launch c");

    shell.call("launcher", &[]);
    expect(&launcher).to_be_shown();
    let row = |title: &str| {
        launcher
            .role("button")
            .with_label(&format!("e2e-launch-{title}: launch {title}"))
    };
    let selected = |title: &str| row(title).element().description == "selected";
    expect(row("c")).to_be_visible();
    assert!(selected("a"));

    // down, down, up: the second row
    shell.keyboard().key("Down");
    shell.keyboard().key("Down");
    shell.keyboard().key("Up");
    eventually("the second row to be selected", || selected("b"));
    assert!(!selected("a") && !selected("c"));
    shell.keyboard().key("Return");
    expect(&launcher).to_be_hidden();
    eventually("the second window to be focused", || {
        session.focused_window().as_deref() == Some("launch b")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_config_item_ranks_above_an_application_and_is_counted_when_started() {
    // "Tribal Rune Kit" matches "trunk" only as scattered letters, so the project's word prefix
    // ranks above it
    let data = applications(&[
        ("e2e-tribal.desktop", "Tribal Rune Kit"),
        ("e2e-pager.desktop", "Pager Paper"),
    ]);
    let shell = start_in(&repo("examples/features/launch-search"), &data);
    let launcher = shell.window("test-launch-search");
    expect(&launcher).to_be_shown();
    expect(&launcher).to_have_keyboard();
    // equal tiers (all start with the text): the title decides until a start is counted
    shell.keyboard().type_text("p");
    expect(launcher.id("row-0")).to_have_text("code: pager");
    expect(launcher.id("row-1")).to_have_text("applications: Pager Paper");
    expect(launcher.id("row-2")).to_have_text("code: platform_trunk");
    shell.keyboard().key("BackSpace");

    // a title that starts with the text, then one that has a word that does, then a fuzzy match
    shell.keyboard().type_text("trunk");
    expect(launcher.id("row-0")).to_have_text("code: trunk-docs");
    expect(launcher.id("row-1")).to_have_text("code: platform_trunk");
    expect(launcher.id("row-2")).to_have_text("applications: Tribal Rune Kit");
    for _ in 0.."trunk".len() {
        shell.keyboard().key("BackSpace");
    }

    shell.keyboard().type_text("platform");
    expect(launcher.id("row-0")).to_have_text("code: platform_trunk");
    shell.keyboard().key("Return");
    expect(launcher.id("started")).to_have_text("started code platform_trunk");
    for _ in 0.."platform".len() {
        shell.keyboard().key("BackSpace");
    }
    shell.keyboard().type_text("p");
    expect(launcher.id("row-0")).to_have_text("code: platform_trunk");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_click_reaches_a_button() {
    let shell = Shell::start(SHELL, repo("examples/features/script-service"));
    let bar = shell.window("test-script-service");
    expect(bar.id("last")).to_have_text("last reads");
    bar.id("ping").click();
    expect(bar.id("last")).to_have_text("last call");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_script_answers_the_query_a_binding_makes() {
    let shell = Shell::start(SHELL, repo("examples/features/script-service"));
    let bar = shell.window("test-script-service");
    // the bar's binding calls `Greeter.greeting("world")`: the call is the request
    expect(bar.id("greeting")).to_have_text("greeting hello world");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_bar_draws_its_first_frame_quickly() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let bar = shell.window("atria-bar");
    let first = shell.first_frame(&bar);
    // a debug build alone takes about 500 ms; the budget leaves room for load
    shell.budget("the bar's first frame", first, Duration::from_secs(4));
}

/// A panel's first open instantiates its content; the next is the one a user feels every day.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_panel_opens_quickly_the_first_time_and_again() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    let first = shell.opens(&panel, || shell.show("atria-panel"));
    shell.budget("the panel opens", first, PANEL_OPENS_FIRST);
    shell.hide("atria-panel");
    expect(&panel).to_be_hidden();
    let again = shell.opens(&panel, || shell.show("atria-panel"));
    shell.budget("the panel opens again", again, PANEL_OPENS_AGAIN);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_notification_banner_opens_quickly() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let banners = shell.window("atria-notifications");
    banners.wait_until_listed();
    let opened = shell.opens(&banners, || {
        let status = Command::new("notify-send")
            .args(["-t", "1500", "e2e", "a banner"])
            .status()
            .expect("notify-send");
        assert!(status.success(), "notify-send");
    });
    shell.budget("a notification banner opens", opened, POPUP_OPENS);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_key_navigation_step_reaches_its_element_quickly() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = navigated(&shell);
    let at = window.id("cursor-at");
    // the first arrow only places the cursor
    shell.keyboard().key("Right");
    expect(at.clone()).to_have_text("a");
    let started = Instant::now();
    shell.keyboard().key("Right");
    expect(at).to_have_text("b");
    shell.budget(
        "a key navigation step",
        started.elapsed(),
        KEY_NAVIGATION_STEP,
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_wheel_notch_scrolls_a_list_sixty_pixels() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/scroll"));
    let rows = shell.window("test-scroll");
    expect(&rows).to_be_shown();
    // a row that stays in view: Slint's search leaves out one scrolled entirely out of it
    let third = rows.id("row-3");
    let before = third.element().y;
    rows.id("row-2").scroll(1);
    eventually("the list to scroll by one notch, 60 px", || {
        (before - third.element().y - 60.0).abs() < 0.5
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_click_area_reports_the_button_and_whole_wheel_notches() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-areas"));
    let areas = shell.window("test-input-areas");
    expect(&areas).to_be_shown();
    let area = areas.id("click-area");
    expect(areas.id("last-click")).to_have_text("none");
    area.click_with(Button::Right);
    expect(areas.id("last-click")).to_have_text("right");
    area.click_with(Button::Middle);
    expect(areas.id("last-click")).to_have_text("middle");
    expect(areas.id("left-clicks")).to_have_text("0");
    area.click();
    expect(areas.id("last-click")).to_have_text("left");
    expect(areas.id("left-clicks")).to_have_text("0!");

    // the wheel turning toward the user is a positive count of the kit and a negative step
    area.scroll(1);
    expect(areas.id("steps-last")).to_have_text("-1");
    area.scroll(-1);
    expect(areas.id("steps-last")).to_have_text("1");
    expect(areas.id("steps-total")).to_have_text("0");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_wheel_notch_scrolls_with_the_wheel_as_its_source() {
    let shell = Shell::start(SHELL, repo("examples/features/pointer"));
    let window = shell.window("test-pointer");
    expect(&window).to_be_shown();
    expect(window.id("scroll")).to_have_text("no scroll yet (0)");
    window.id("scroll").scroll(1);
    expect(window.id("scroll")).to_have_text("wheel (1)");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_press_that_lasts_is_held_once_and_keys_pressed_by_it_stay_down_until_the_release() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-areas"));
    let areas = shell.window("test-input-areas");
    expect(&areas).to_be_shown();
    expect(areas.id("events")).to_have_text("");
    areas.id("key-area").hover();
    shell.pointer().press(Button::Left);
    expect(areas.id("events")).to_have_text("P");
    expect(areas.id("typed")).to_have_text("vx");
    // `held` comes once after the delay, and the key is still down
    eventually("held after the delay", || areas.id("events").text() == "PH");
    wait(Duration::from_millis(400));
    expect(areas.id("events")).to_have_text("PH");
    expect(areas.id("typed")).to_have_text("vx");
    shell.pointer().release(Button::Left);
    expect(areas.id("events")).to_have_text("PHR");
    expect(areas.id("typed")).to_have_text("vx^x");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_held_click_area_repeats_while_pressed_and_stops_at_the_release() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-areas"));
    let areas = shell.window("test-input-areas");
    expect(&areas).to_be_shown();
    areas.id("repeat-area").hover();
    shell.pointer().press(Button::Left);
    eventually("the repeats to add up", || {
        areas
            .id("repeats")
            .text()
            .parse::<u32>()
            .is_ok_and(|n| n >= 4)
    });
    shell.pointer().release(Button::Left);
    let after = areas.id("repeats").text();
    wait(Duration::from_millis(300));
    expect(areas.id("repeats")).to_have_text(&after);
}

/// A shell that may type into other clients, with the window of `input-method`.
fn typing_shell() -> Shell {
    Shell::builder(SHELL, repo("crates/runtime/atria/tests/e2e/input-method"))
        .env("ATRIA_INPUT_METHOD", "always")
        .start()
}

fn field(purpose: &str, hidden: bool) -> TextField {
    TextField {
        purpose: purpose.to_owned(),
        hidden,
        surrounding: "hello".to_owned(),
        cursor: 3,
    }
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_text_field_of_another_client_shows_its_purpose_and_takes_committed_text() {
    let session = Session::require();
    let shell = typing_shell();
    let window = shell.window("test-input-method");
    expect(&window).to_be_shown();
    expect(window.id("state")).to_have_text("available");
    expect(window.id("active")).to_have_text("idle");
    let client = session.open_text_field("typing target", field("email", false));
    expect(window.id("active")).to_have_text("active");
    expect(window.id("purpose")).to_have_text("email");
    expect(window.id("around")).to_have_text("[hello]3");
    window.id("commit").click();
    eventually("the text to arrive", || client.written() == ["commit:hi"]);
    window.id("delete").click();
    eventually("the delete to arrive", || {
        client.written() == ["commit:hi", "delete:1,0"]
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn keys_reach_the_client_with_the_keyboard_through_the_virtual_keyboard() {
    let session = Session::require();
    let shell = typing_shell();
    let window = shell.window("test-input-method");
    expect(&window).to_be_shown();
    let client = session.open_text_field("typing target", field("email", false));
    expect(window.id("active")).to_have_text("active");
    window.id("key-a").click();
    eventually("the letter to arrive", || client.keys() == ["a"]);
    window.id("key-backspace").click();
    eventually("Backspace to arrive", || {
        client.keys() == ["a", "BackSpace"]
    });
    // Shift+b is the keysym B, which only arrives with the modifier state sent before the key
    window.id("key-shift-b").click();
    eventually("Shift+b to arrive", || {
        client.keys() == ["a", "BackSpace", "B"]
    });
    window.id("key-ctrl-left").click();
    eventually("Ctrl+Left to arrive", || {
        client.keys() == ["a", "BackSpace", "B", "Left"]
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn keys_reach_a_client_that_never_enables_text_input() {
    let session = Session::require();
    let shell = typing_shell();
    let window = shell.window("test-input-method");
    expect(&window).to_be_shown();
    let client = session.open_window("no text input");
    expect(window.id("active")).to_have_text("idle");
    window.id("key-a").click();
    eventually("the letter to arrive", || client.keys() == ["a"]);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn no_key_is_sent_unless_the_shell_was_started_allowing_the_input_method() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-method"));
    let window = shell.window("test-input-method");
    expect(&window).to_be_shown();
    let client = session.open_window("no text input");
    window.id("key-a").click();
    wait(Duration::from_millis(300));
    assert_eq!(client.keys(), Vec::<String>::new());
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_password_field_gives_no_surrounding_text() {
    let session = Session::require();
    let shell = typing_shell();
    let window = shell.window("test-input-method");
    expect(&window).to_be_shown();
    let _client = session.open_text_field("secret target", field("password", true));
    expect(window.id("active")).to_have_text("active");
    expect(window.id("purpose")).to_have_text("password");
    expect(window.id("around")).to_have_text("[]0");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn another_input_method_on_the_seat_makes_it_unavailable() {
    let session = Session::require();
    let _holder = session.hold_input_method();
    let shell = typing_shell();
    let window = shell.window("test-input-method");
    expect(&window).to_be_shown();
    expect(window.id("state")).to_have_text("in use");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_input_method_is_off_unless_the_shell_was_started_allowing_it() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-method"));
    let window = shell.window("test-input-method");
    expect(&window).to_be_shown();
    expect(window.id("state")).to_have_text("not configured");
}

/// What the slider's `moved` last asked for and what it shows, in percent.
fn asked_and_shown(areas: &atria_e2e::Window) -> (String, String) {
    (areas.id("asked").text(), areas.id("shown").text())
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_slider_area_asks_for_values_and_leaves_its_bound_value_to_the_config() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-areas"));
    let areas = shell.window("test-input-areas");
    expect(&areas).to_be_shown();
    let slider = areas.id("slider");
    assert_eq!(asked_and_shown(&areas), ("-100".into(), "50".into()));

    // a press a quarter along asks for about 0.25; the bound value stays until the config sets it
    slider.click_at(0.25, 0.5);
    eventually("the click to ask for a quarter", || {
        areas
            .id("asked")
            .text()
            .parse::<i32>()
            .is_ok_and(|asked| (24..=26).contains(&asked))
    });
    expect(areas.id("shown")).to_have_text("50");
    shell.call("set-bound", &["0.8"]);
    expect(areas.id("shown")).to_have_text("80");

    // while pressed, what is shown is the pointer's value, and a drag keeps asking
    slider.hover_at(0.25, 0.5);
    shell.pointer().press(Button::Left);
    slider.hover_at(0.75, 0.5);
    eventually("the drag to ask for three quarters and show it", || {
        let (asked, shown) = asked_and_shown(&areas);
        [asked, shown]
            .iter()
            .all(|percent| percent.parse::<i32>().is_ok_and(|p| (74..=76).contains(&p)))
    });
    shell.pointer().release(Button::Left);
    expect(areas.id("shown")).to_have_text("80");

    // a notch is one step from the bound value; toward the user lowers it
    slider.scroll(1);
    expect(areas.id("asked")).to_have_text("75");
    slider.scroll(-1);
    expect(areas.id("asked")).to_have_text("85");
    shell.call("set-bound", &["0.5"]);
    slider.scroll(-1);
    expect(areas.id("asked")).to_have_text("55");

    // a slider with `maximum: 1.5` maps the pointer's fraction onto its range, and steps down from
    // its top by one step
    let wide = areas.id("slider-wide");
    wide.click_at(0.75, 0.5);
    eventually("the click to ask for 1.125", || {
        areas
            .id("asked-wide")
            .text()
            .parse::<i32>()
            .is_ok_and(|asked| (112..=113).contains(&asked))
    });
    wide.scroll(1);
    expect(areas.id("asked-wide")).to_have_text("145");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_disabled_slider_area_takes_no_click_no_notch_and_no_key() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-areas"));
    let areas = shell.window("test-input-areas");
    expect(&areas).to_be_shown();
    let off = areas.id("slider-off");
    off.click_at(0.25, 0.5);
    off.scroll(1);
    off.scroll(-1);
    // an enabled slider after it, to see that the events had time to arrive
    areas.id("slider").click_at(0.25, 0.5);
    eventually("the enabled slider to answer", || {
        areas.id("asked").text() != "-100"
    });
    expect(areas.id("asked-off")).to_have_text("-100");

    // key navigation steps over it: Down from the wide slider has nowhere to go. Up is the key
    // after it: from the wide slider it leads to the first, from the off one to the wide
    press(&shell, &["Down", "Down", "Down", "Up"]);
    expect(areas.id("cursor-at")).to_have_text("slider");

    // keys a slider takes step it, and the off one is not the slider they reach
    let asked = areas.id("asked").text();
    press(&shell, &["Right", "Right"]);
    eventually("the enabled slider to take the key", || {
        areas.id("asked").text() != asked
    });
    assert_eq!(areas.id("asked-off").text(), "-100");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_binding_that_asks_only_when_its_condition_holds_is_answered() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/order"));
    let window = shell.window("test-order");
    expect(&window).to_be_shown();
    shell.keyboard().type_text("6*7=");
    expect(window.id("answer")).to_have_text("= 42");
}

/// The length of the fades and lingers in the test configs: long, so a read late by up to
/// `FADE / 2` still finds the fade between its ends.
const FADE: Duration = Duration::from_millis(3000);

/// A little more than a fade: the time to wait for one to be over.
const FADE_OVER: Duration = Duration::from_millis(3200);

/// How far a fade that started at the action has got, read this long after the window's frame (or
/// the call's return): Slint's opacity at the time of the read.
const FADE_SAMPLE: Duration = Duration::from_millis(100);

#[expect(
    clippy::disallowed_methods,
    reason = "the tests measure how far a fade got in a given time, idle the shell before it, and check that a state holds for a while"
)]
fn wait(duration: Duration) {
    std::thread::sleep(duration);
}

fn assert_mid_fade(what: &str, opacity: f64) {
    eprintln!("e2e fade {what}: opacity {opacity:.3} {FADE_SAMPLE:?} after the start");
    assert!(
        (0.01..0.5).contains(&opacity),
        "{what}: a {FADE:?} fade read {FADE_SAMPLE:?} after it started is at {opacity}"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_fade_in_of_a_window_shown_again_by_an_ipc_call_animates() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/fade"));
    let window = shell.window("test-fade-shown");
    shell.opens(&window, || shell.call("fade-shown", &[]));
    shell.call("fade-away", &[]);
    wait(FADE_OVER);
    shell.hide("test-fade-shown");
    expect(&window).to_be_hidden();
    // the window isn't drawn meanwhile, as between two keybindings
    wait(FADE_OVER);
    shell.opens(&window, || shell.call("fade-shown", &[]));
    wait(FADE_SAMPLE);
    assert_mid_fade("shown by ipc", window.id("shown-box").element().opacity);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_fade_in_started_by_an_ipc_call_that_sets_a_property_animates() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/fade"));
    let window = shell.window("test-fade-flag");
    expect(&window).to_be_shown();
    let before = window.id("flag-box").element().opacity;
    assert!(before < 0.01, "the box starts transparent, not at {before}");
    // let the shell go idle, as it is when a keybinding calls it
    wait(Duration::from_millis(500));
    shell.call("fade-flag", &[]);
    wait(FADE_SAMPLE);
    assert_mid_fade("flag by ipc", window.id("flag-box").element().opacity);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_fade_in_started_by_a_key_animates() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/fade"));
    let window = shell.window("test-fade-flag");
    expect(&window).to_be_shown();
    wait(Duration::from_millis(500));
    // the control: a Wayland key event reaches Slint after moving the clock
    shell.keyboard().key("Return");
    wait(FADE_SAMPLE);
    assert_mid_fade("flag by key", window.id("flag-box").element().opacity);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_layout_made_by_if_directly_in_a_window_sizes_the_window() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/if-sizing"));
    let window = shell.window("test-if-sizing");
    shell.opens(&window, || shell.show("test-if-sizing"));
    let height = || {
        shell
            .stats()
            .windows
            .iter()
            .find(|stats| stats.namespace == "test-if-sizing")
            .map(|stats| stats.height)
    };
    // the compiler's edition 1.18 leaves a child made by `if` out of its parent's size: 1 high
    eventually("the window as high as its bar", || height() == Some(40));
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn appear_fades_in_rows_added_while_hidden_and_while_shown_and_then_rests() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/appear"));
    let window = shell.window("test-appear");
    expect(&window).to_be_hidden();
    shell.call("add-row", &[]);
    shell.opens(&window, || shell.show("test-appear"));
    wait(FADE_SAMPLE);
    assert_mid_fade(
        "row added while hidden",
        window.id("row-0").element().opacity,
    );

    wait(FADE_OVER);
    shell.call("add-row", &[]);
    wait(FADE_SAMPLE);
    assert_mid_fade(
        "row added while shown",
        window.id("row-1").element().opacity,
    );

    wait(FADE_OVER);
    let drawn = |shell: &Shell| {
        shell
            .stats()
            .windows
            .iter()
            .find(|stats| stats.namespace == "test-appear")
            .map(|stats| stats.frames.drawn)
    };
    // a reading taken while the last frame of the fade was drawn would differ
    drawn(&shell);
    let readings: Vec<_> = (0..4)
        .map(|_| {
            wait(Duration::from_millis(500));
            drawn(&shell)
        })
        .collect();
    eprintln!("e2e appear: frames drawn at rest {readings:?}");
    assert!(
        readings.iter().all(|drawn| *drawn == readings[0]),
        "the window drew while nothing animates: {readings:?}"
    );
    assert!(readings[0].is_some_and(|drawn| drawn > 0));
}

fn lingering(shell: &Shell, namespace: &str) -> bool {
    shell
        .window(namespace)
        .stats()
        .is_some_and(|stats| stats.shown)
}

fn assert_fading_out(what: &str, opacity: f64) {
    eprintln!("e2e linger {what}: opacity {opacity:.3} {FADE_SAMPLE:?} after the hide");
    assert!(
        (0.5..0.99).contains(&opacity),
        "{what}: a {FADE:?} fade-out read {FADE_SAMPLE:?} after the hide is at {opacity}"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_lingering_window_fades_out_and_lets_go_of_keys_and_clicks() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/linger"));
    let window = shell.window("test-linger");
    let under = shell.window("test-linger-under");
    expect(&under).to_be_shown();
    expect(&window).to_be_hidden();

    // the very first show fades in too
    shell.opens(&window, || shell.show("test-linger"));
    wait(FADE_SAMPLE);
    assert_mid_fade("first show", window.id("box").element().opacity);
    wait(FADE_OVER);
    shell.keyboard().type_text("ab");
    expect(window.id("field")).to_have_text("ab");

    shell.hide("test-linger");
    wait(FADE_SAMPLE);
    assert_fading_out("hide", window.id("box").element().opacity);
    assert!(
        lingering(&shell, "test-linger"),
        "the window stays shown while it lingers"
    );
    shell.keyboard().type_text("cd");
    // a click on the button, through the window that lingers over it
    under.id("count").click();
    expect(under.id("count")).to_have_text("clicks 1");
    assert!(
        lingering(&shell, "test-linger"),
        "the keys and the click came during the linger, not after it"
    );
    assert_eq!(window.id("field").text(), "ab", "typing during the linger");
    assert_eq!(under.id("sink").text(), "cd", "where the keys go instead");
    expect(&window).to_be_hidden();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn showing_a_lingering_window_again_turns_the_fade_around_without_unmapping_it() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/linger"));
    let window = shell.window("test-linger");
    shell.opens(&window, || shell.show("test-linger"));
    wait(FADE_OVER);

    shell.hide("test-linger");
    wait(Duration::from_millis(1200));
    let falling = window.id("box").element().opacity;
    shell.show("test-linger");
    // long enough for the rise to show against the fall during the call
    wait(Duration::from_millis(1000));
    let rising = window.id("box").element().opacity;
    eprintln!("e2e linger turned around: {falling:.3} then {rising:.3}");
    assert!(
        rising > falling && rising < 0.99,
        "the fade turns around: {falling} then {rising}"
    );

    // past where the first linger would have ended
    for _ in 0..12 {
        assert!(lingering(&shell, "test-linger"), "it was never unmapped");
        wait(Duration::from_millis(100));
    }
    shell.keyboard().type_text("z");
    expect(window.id("field")).to_have_text("z");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_without_a_linger_fades_in_and_is_gone_at_once() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/linger"));
    let window = shell.window("test-linger-zero");
    shell.opens(&window, || shell.show("test-linger-zero"));
    wait(FADE_SAMPLE);
    assert_mid_fade("no linger", window.id("zero-box").element().opacity);

    shell.hide("test-linger-zero");
    assert!(
        !lingering(&shell, "test-linger-zero"),
        "a window without a linger is hidden as the call returns"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_shows_while_its_condition_holds_and_a_hide_in_between_stands() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/shown-while"));
    let window = shell.window("test-shown-while");
    expect(&shell.window("test-shown-while-control")).to_be_shown();
    expect(&window).to_be_hidden();

    shell.opens(&window, || shell.call("set-flag", &["true"]));
    expect(window.id("state")).to_have_text("visible");

    // the hide plays the linger: mapped while it leaves, then gone
    shell.call("set-flag", &["false"]);
    expect(window.id("state")).to_have_text("leaving");
    assert!(lingering(&shell, "test-shown-while"), "the linger plays");
    expect(&window).to_be_hidden();

    // a hide while the condition holds stands until the next false-to-true
    shell.opens(&window, || shell.call("set-flag", &["true"]));
    shell.hide("test-shown-while");
    expect(&window).to_be_hidden();
    wait(Duration::from_millis(300));
    assert!(!lingering(&shell, "test-shown-while"), "still hidden");
    shell.call("set-flag", &["false"]);
    wait(Duration::from_millis(300));
    assert!(
        !lingering(&shell, "test-shown-while"),
        "false does not show it"
    );
    shell.opens(&window, || shell.call("set-flag", &["true"]));
    expect(&window).to_be_shown();
}

/// A `Logic` window never maps, so no frame settles its probes: a command it asks for through
/// `Sources.output` after its creation never ran until the runtime settled them after the change
/// handlers.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_logic_window_reads_an_answered_query_for_new_arguments() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/logic-queries"));
    let display = shell.window("test-logic-queries");
    expect(display.id("text")).to_have_text("first");
    shell.call("say", &["second"]);
    expect(display.id("text")).to_have_text("second");
}

/// Two requests the shell takes in one turn of its event loop each show their value to a
/// `changed` handler, not only the last. The clients race, so a round may not land in one turn:
/// every round must count both, and a shell that ran the handlers once for the pair fails in the
/// rounds that do.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn requests_handled_in_one_turn_each_run_the_change_handlers() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/change-bursts"));
    let counter = shell.window("test-change-bursts");
    expect(counter.id("seen")).to_have_text("seen 0");
    for round in 0..40 {
        std::thread::scope(|scope| {
            for request in 0..2 {
                let value = (round * 2 + request).to_string();
                let shell = &shell;
                scope.spawn(move || shell.call("set", &[&value]));
            }
        });
        expect(counter.id("seen")).to_have_text(&format!("seen {}", (round + 1) * 2));
    }
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_on_a_powered_off_output_is_hidden_until_the_output_is_on_again() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/output-power"));
    let strip = shell.window("test-output-power").on_output("HEADLESS-1");
    expect(strip.id("state")).to_have_text("shown");

    session.swaymsg(&["output", "HEADLESS-1", "power", "off"]);
    expect(strip.id("state")).to_have_text("hidden");

    session.swaymsg(&["output", "HEADLESS-1", "power", "on"]);
    expect(strip.id("state")).to_have_text("shown");
}

/// Enables the outputs the session had when it was made, which a test disabled.
struct OutputsEnabled<'a>(&'a Session, Vec<String>);

impl Drop for OutputsEnabled<'_> {
    fn drop(&mut self) {
        for name in &self.1 {
            drop(self.0.try_swaymsg(&["output", name, "enable"]));
        }
    }
}

/// Starts the no-output shell and disables the session's only output.
fn without_output(session: &Session) -> (Shell, Vec<String>) {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/no-output"));
    let outputs = session.outputs();
    for name in &outputs {
        session.swaymsg(&["output", name, "disable"]);
    }
    eventually("the outputs to be gone", || !session.has_outputs());
    (shell, outputs)
}

fn enable_outputs(session: &Session, outputs: &[String]) {
    for name in outputs {
        session.swaymsg(&["output", name, "enable"]);
    }
    eventually("the outputs to be back", || session.has_outputs());
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_shown_while_no_output_exists_shows_when_one_comes() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let (shell, outputs) = without_output(&session);
    let _enabled = OutputsEnabled(&session, outputs.clone());
    let window = shell.window("test-no-output-followed");
    shell.call("want", &["true"]);
    expect(&window).to_be_hidden();
    enable_outputs(&session, &outputs);
    expect(&window).to_be_shown();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_asked_for_while_no_output_exists_shows_when_one_comes() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let (shell, outputs) = without_output(&session);
    let _enabled = OutputsEnabled(&session, outputs.clone());
    let window = shell.window("test-no-output-asked");
    shell.show("test-no-output-asked");
    expect(&window).to_be_hidden();
    enable_outputs(&session, &outputs);
    expect(&window).to_be_shown();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shown_window_whose_only_output_goes_and_comes_back_is_shown_again() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/no-output"));
    let window = shell.window("test-no-output-asked");
    shell.opens(&window, || shell.show("test-no-output-asked"));
    let outputs = session.outputs();
    let _enabled = OutputsEnabled(&session, outputs.clone());
    for name in &outputs {
        session.swaymsg(&["output", name, "disable"]);
    }
    eventually("the outputs to be gone", || !session.has_outputs());
    expect(&window).to_be_hidden();
    enable_outputs(&session, &outputs);
    expect(&window).to_be_shown();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_stops_being_wanted_while_no_output_exists_stays_hidden() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let (shell, outputs) = without_output(&session);
    let _enabled = OutputsEnabled(&session, outputs.clone());
    let window = shell.window("test-no-output-followed");
    let asked = shell.window("test-no-output-asked");
    shell.call("want", &["true"]);
    shell.show("test-no-output-asked");
    // long enough for the compositor to have closed them
    wait(Duration::from_millis(300));
    shell.call("want", &["false"]);
    shell.hide("test-no-output-asked");
    enable_outputs(&session, &outputs);
    wait(Duration::from_millis(500));
    expect(&window).to_be_hidden();
    expect(&asked).to_be_hidden();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_sway_binding_reaches_a_config_that_imports_no_compositor_global() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/bindings"));
    let counter = shell.window("test-bindings");
    expect(counter.id("calls")).to_have_text("calls: 0");
    let _count = session.bind("Ctrl+Alt+F11", "nop atria call count");
    shell.keyboard().chord("Ctrl+Alt+F11");
    expect(counter.id("calls")).to_have_text("calls: 1");
    shell.keyboard().chord("Ctrl+Alt+F11");
    expect(counter.id("calls")).to_have_text("calls: 2");
}

/// Where a click lands on the kit's client: the client's buffer is 64 pixels square at the top
/// left of its container, and sway focuses a window only for a click on its container.
const CLIENT_CLICK: (i32, i32) = (30, 60);

/// Fails when `locator` doesn't keep `text` for the whole of `during`.
fn stays(locator: &atria_e2e::Locator, text: &str, during: Duration) {
    let until = Instant::now() + during;
    while Instant::now() < until {
        assert_eq!(locator.text(), text, "it changed within {during:?}");
        wait(Duration::from_millis(40));
    }
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn has_keyboard_follows_a_click_between_two_windows_of_ours_and_another_client() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/has-keyboard"));
    let first = shell.window("test-keyboard").id("state");
    let second = shell.window("test-keyboard-second").id("state");
    expect(first.clone()).to_have_text("no keyboard");
    expect(second.clone()).to_have_text("no keyboard");
    let _client = session.open_window("keyboard client");

    // a click takes the keyboard, and gives it up for the next window that takes it
    first.click();
    expect(first.clone()).to_have_text("keyboard");
    second.click();
    expect(second.clone()).to_have_text("keyboard");
    expect(first.clone()).to_have_text("no keyboard");
    // the window's stats say the same, for a test that has no element to read
    let (first_window, second_window) = (
        shell.window("test-keyboard"),
        shell.window("test-keyboard-second"),
    );
    eventually("the stats to follow the keyboard", || {
        second_window.keyboard_focused() && !first_window.keyboard_focused()
    });
    first.click();
    expect(first.clone()).to_have_text("keyboard");
    expect(second.clone()).to_have_text("no keyboard");

    // a click on another program's window takes it too
    shell.pointer().move_to(CLIENT_CLICK.0, CLIENT_CLICK.1);
    shell.pointer().click();
    expect(first.clone()).to_have_text("no keyboard");
    eventually("the client to have the keyboard", || {
        session.focused_window().as_deref() == Some("keyboard client")
    });
    first.click();
    expect(first).to_have_text("keyboard");
}

/// `Surface.pointer-over` is true while the pointer is anywhere on the window or its popup, and
/// false once it is on another window.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn pointer_over_follows_the_pointer_onto_a_window_its_popup_and_away() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/pointer-over"));
    let window = shell.window("test-pointer-over");
    let other = shell.window("test-pointer-over-other");
    let state = window.id("state");
    expect(state.clone()).to_have_text("away");

    other.id("other").hover();
    expect(state.clone()).to_have_text("away");
    window.id("open").hover();
    expect(state.clone()).to_have_text("over");
    other.id("other").hover();
    expect(state.clone()).to_have_text("away");

    // the popup is part of its window
    window.id("open").click();
    expect(window.id("inside")).to_be_visible();
    // the popup hangs below the window, which sits at the top right
    shell.pointer().move_to(1750, 105);
    expect(state.clone()).to_have_text("over");
    window.id("open").hover();
    expect(state.clone()).to_have_text("over");
    shell.pointer().move_to(1750, 105);
    other.id("other").hover();
    expect(state).to_have_text("away");
}

/// `Keyboard.modifiers` is what the compositor reports to the window that has the keyboard: the
/// held modifiers while one of ours has it, none once it is in another program's window.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn keyboard_modifiers_are_held_while_a_window_of_ours_has_the_keyboard_and_none_after() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/has-keyboard"));
    let second = shell.window("test-keyboard-second");
    let modifiers = second.id("modifiers");
    expect(modifiers.clone()).to_have_text("none");
    let _client = session.open_window("keyboard client");

    second.id("state").click();
    expect(second.id("state")).to_have_text("keyboard");
    shell.keyboard().press("Shift_L");
    expect(modifiers.clone()).to_have_text("shift");

    // the keyboard goes to the client with Shift still held: no window of ours is told
    shell.pointer().move_to(CLIENT_CLICK.0, CLIENT_CLICK.1);
    shell.pointer().click();
    expect(second.id("state")).to_have_text("no keyboard");
    expect(modifiers.clone()).to_have_text("none");

    shell.keyboard().release("Shift_L");
    second.id("state").click();
    expect(second.id("state")).to_have_text("keyboard");
    expect(modifiers).to_have_text("none");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_of_the_window_keeps_it_the_keyboard() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/has-keyboard"));
    let window = shell.window("test-keyboard");
    let state = window.id("state");
    state.click();
    expect(state.clone()).to_have_text("keyboard");

    window.id("open").click();
    expect(window.id("inside")).to_be_visible();
    stays(&state, "keyboard", Duration::from_millis(600));
    window.id("inside").click();
    expect(window.id("inside")).to_have_count(0);
    stays(&state, "keyboard", Duration::from_millis(600));
}

/// A bar that turns exclusive for its own popup takes the keyboard before the popup's grab starts
/// (a grab keeps the compositor from handing the keyboard to its layer afterwards), keeps the popup
/// and types into it, and the keys go back to the client window once the popup is closed and the
/// bar is `none` again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_bar_that_turns_exclusive_for_its_popup_keeps_the_popup_and_its_keys() {
    let session = Session::require();
    let shell = Shell::start(
        SHELL,
        repo("crates/runtime/atria/tests/e2e/popup-exclusive"),
    );
    let bar = shell.window("test-popup-exclusive");
    let _client = session.open_window("keyboard client");
    eventually("the client to have the keyboard", || {
        session.focused_window().as_deref() == Some("keyboard client")
    });
    let field = bar.id("field");

    bar.id("open").click();
    expect(field.clone()).to_be_visible();
    // the bar turned exclusive with the popup: the popup stays
    expect(bar.id("state")).to_have_text("keyboard");
    wait(Duration::from_millis(600));
    expect(field.clone()).to_be_visible();
    shell.keyboard().type_text("abc");
    expect(field.clone()).to_have_text("abc");

    bar.id("outside").click();
    expect(field).to_have_count(0);
    expect(bar.id("state")).to_have_text("no keyboard");
    eventually("the client to have the keyboard again", || {
        session.focused_window().as_deref() == Some("keyboard client")
    });
}

/// A layer surface that turns exclusive while its popup is open keeps the popup: it is the
/// window's own, unlike the popups of another window, which the exclusive surface closes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_stays_when_its_own_window_turns_exclusive_later() {
    let shell = Shell::start(
        SHELL,
        repo("crates/runtime/atria/tests/e2e/popup-exclusive"),
    );
    let bar = shell.window("test-popup-late");
    bar.id("open").click();
    expect(bar.id("take")).to_be_visible();
    bar.id("take").activate();
    expect(bar.id("wants")).to_have_text("exclusive");
    wait(Duration::from_millis(600));
    expect(bar.id("take")).to_be_visible();
}

/// A popup that moves in the turns after its creation (a tooltip that follows the pointer), before
/// its initial commit, sends no `xdg_popup.reposition` until it has started: wlroots asserts the
/// surface is initialized and aborts the compositor, which ends the session.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_that_moves_before_its_first_commit_is_repositioned_after_it() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/popup-move"));
    let bar = shell.window("test-popup-move");
    expect(bar.id("state")).to_have_text("closed");
    for round in 0..4 {
        // a burst of motions: some arrive between the popup's creation and its start
        for step in 0..120 {
            shell.pointer().move_to(10 + step, 10 + (step % 2));
        }
        expect(bar.id("state")).to_have_text("open");
        wait(Duration::from_millis(200));
        assert!(
            session.try_swaymsg(&["nop"]).is_ok(),
            "sway is gone after round {round}"
        );
        bar.id("close").click();
        expect(bar.id("state")).to_have_text("closed");
    }
}

/// The compositor slides a popup that hangs over the output's edge back onto it, so the kit can't
/// reach its button from the config's `x` and `y`: the elements `msg elements` lists in a popup
/// carry the popup's place, and a click on one lands on it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_click_reaches_a_button_in_a_popup_the_compositor_moved() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/popup-place"));
    let bar = shell.window("test-popup-place");
    expect(bar.id("state")).to_have_text("nothing");
    bar.id("open").click();
    let pick = bar.id("pick");
    expect(pick.clone()).to_be_visible();
    let element = pick.element();
    assert!(element.popup, "{element:?}");
    // the popup asked for x = 100 in a bar 200 wide; sliding back moves its button off the 200
    assert!(
        (element.x - 150.0).abs() < 1.0,
        "the button sits at x = 150 once the popup slid by 50, not at {}",
        element.x
    );
    assert!(!bar.id("open").element().popup);
    pick.click();
    expect(bar.id("state")).to_have_text("picked");
    expect(pick).to_have_count(0);
}

const POPUP_KEYBOARD: &str = "crates/runtime/atria/tests/e2e/popup-keyboard";

/// A bar with `KeyboardFocus.none` and nothing bound to its popup: the open popup takes the
/// keyboard by itself (arrows move the cursor in it, text reaches its field, the bar's
/// `has-keyboard` turns true), Escape closes it, and the keys go back to the client window.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_of_a_bar_without_keyboard_takes_the_keys_and_gives_them_back() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(POPUP_KEYBOARD));
    let bar = shell.window("test-popup-keyboard");
    let _client = session.open_window("keyboard client");
    eventually("the client to have the keyboard", || {
        session.focused_window().as_deref() == Some("keyboard client")
    });
    expect(bar.id("state")).to_have_text("no keyboard");

    bar.id("open").click();
    let field = bar.id("field");
    expect(field.clone()).to_be_visible();
    expect(bar.id("state")).to_have_text("keyboard");
    let at = bar.id("cursor-at");
    for (key, wanted) in [("Down", "m1"), ("Down", "m2")] {
        shell.keyboard().key(key);
        expect(at.clone()).to_have_text(wanted);
    }
    // a field takes the arrows once it has the focus, so the button hands it over
    shell.keyboard().key("Return");
    shell.keyboard().type_text("abc");
    expect(field.clone()).to_have_text("abc");

    shell.keyboard().key("Escape");
    expect(field).to_have_count(0);
    expect(bar.id("state")).to_have_text("no keyboard");
    eventually("the client to have the keyboard again", || {
        session.focused_window().as_deref() == Some("keyboard client")
    });
}

/// A sub-menu keeps the keys in the top popup, and closing it gives them back to its parent popup,
/// not to the client window.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_sub_menu_takes_the_keys_and_closing_it_gives_them_to_its_parent_popup() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(POPUP_KEYBOARD));
    let bar = shell.window("test-popup-keyboard");
    let _client = session.open_window("keyboard client");
    eventually("the client to have the keyboard", || {
        session.focused_window().as_deref() == Some("keyboard client")
    });

    bar.id("open").click();
    expect(bar.id("field")).to_be_visible();
    let at = bar.id("cursor-at");
    press(&shell, &["Down", "Down", "Down"]);
    expect(at.clone()).to_have_text("sub");
    shell.keyboard().key("Return");
    expect(bar.id("s1")).to_be_visible();
    for (key, wanted) in [("Down", "s1"), ("Down", "s2")] {
        shell.keyboard().key(key);
        expect(at.clone()).to_have_text(wanted);
    }

    shell.keyboard().key("Escape");
    expect(bar.id("s1")).to_have_count(0);
    expect(bar.id("m1")).to_be_visible();
    expect(bar.id("state")).to_have_text("keyboard");
    // the parent popup has the keys: the cursor starts again in it
    shell.keyboard().key("Down");
    expect(at.clone()).to_have_text("m1");
    shell.keyboard().key("Down");
    expect(at).to_have_text("m2");
    shell.keyboard().key("Return");
    shell.keyboard().type_text("ab");
    expect(bar.id("field")).to_have_text("ab");

    shell.keyboard().key("Escape");
    expect(bar.id("field")).to_have_count(0);
    eventually("the client to have the keyboard again", || {
        session.focused_window().as_deref() == Some("keyboard client")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_panel_closes_itself_when_the_keyboard_goes_to_another_window_and_not_for_a_bar() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/has-keyboard"));
    let panel = shell.window("test-keyboard-closing");
    let bar = shell.window("test-keyboard-bar");
    let _client = session.open_window("keyboard client");

    shell.show("test-keyboard-closing");
    expect(&panel).to_be_shown();
    // before a click it never had the keyboard, so there is nothing to lose
    stays(
        &panel.id("state"),
        "no keyboard",
        Duration::from_millis(400),
    );
    expect(&panel).to_be_shown();
    panel.id("state").click();
    expect(panel.id("state")).to_have_text("keyboard");

    // a bar that takes no keyboard leaves it where it is: the panel stays
    bar.id("bar").click();
    stays(&panel.id("state"), "keyboard", Duration::from_millis(600));
    expect(&panel).to_be_shown();

    shell.pointer().move_to(CLIENT_CLICK.0, CLIENT_CLICK.1);
    shell.pointer().click();
    expect(&panel).to_be_hidden();

    // and it opens again with a fresh start
    shell.show("test-keyboard-closing");
    expect(&panel).to_be_shown();
    expect(panel.id("state")).to_have_text("no keyboard");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shown_window_takes_keys_in_its_forward_focus_and_a_hidden_one_lets_go() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/focus"));
    let window = shell.window("test-focus");
    let field = window.id("field");
    let focus = window.id("focus");
    expect(&window).to_be_hidden();

    // shown by IPC, without a focus call in the config
    shell.opens(&window, || shell.show("test-focus"));
    expect(focus.clone()).to_have_text("focused");
    shell.keyboard().type_text("abc");
    expect(field.clone()).to_have_text("abc");

    // hidden: the focus goes when the linger starts, while the window is still mapped
    shell.hide("test-focus");
    assert!(lingering(&shell, "test-focus"), "the linger plays");
    expect(focus.clone()).to_have_text("unfocused");
    expect(&window).to_be_hidden();
    expect(focus.clone()).to_have_text("unfocused");

    // shown again, it takes keys again, also after the focus moved to another element
    shell.opens(&window, || shell.show("test-focus"));
    expect(focus.clone()).to_have_text("focused");
    window.id("other").click();
    expect(focus.clone()).to_have_text("unfocused");
    shell.hide("test-focus");
    expect(&window).to_be_hidden();
    shell.opens(&window, || shell.show("test-focus"));
    expect(focus.clone()).to_have_text("focused");
    shell.keyboard().type_text("d");
    expect(field.clone()).to_have_text("abcd");

    // a show during the linger takes the focus back too
    window.id("other").click();
    shell.hide("test-focus");
    assert!(lingering(&shell, "test-focus"), "the linger plays");
    shell.show("test-focus");
    expect(focus).to_have_text("focused");
    shell.keyboard().type_text("e");
    expect(field).to_have_text("abcde");
}

/// A config that focuses an element before the show keeps it: the runtime gives `forward-focus` the
/// focus only when nothing has it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_focus_the_config_set_before_the_show_stands() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/focus"));
    let window = shell.window("test-focus-menu");
    let field = window.id("launcher-field");

    // the launcher exists, and focused its field in `init`, before the window is shown
    shell.call("prepare", &[]);
    field.element();
    shell.opens(&window, || shell.show("test-focus-menu"));
    shell.keyboard().type_text("abc");
    expect(field.clone()).to_have_text("abc");
    assert_eq!(window.id("keys-typed").text(), "");

    // closed and opened again: the state creates the launcher anew before the show
    shell.call("close", &[]);
    expect(&window).to_be_hidden();
    shell.opens(&window, || shell.call("open-launcher", &[]));
    shell.keyboard().type_text("d");
    expect(field).to_have_text("d");
    assert_eq!(window.id("keys-typed").text(), "");
}

fn demanded_by(shell: &Shell, global: &str) -> Vec<String> {
    shell
        .stats()
        .services
        .iter()
        .find(|service| service.global == global)
        .map(|service| service.demanded_by.clone())
        .unwrap_or_default()
}

fn demanded_by_the_popup_window(shell: &Shell) -> bool {
    demanded_by(shell, "System")
        .iter()
        .any(|window| window.starts_with("test-popup-wants"))
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_reads_data_while_it_is_open_and_a_click_outside_ends_it() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/popup-wants"));
    let window = shell.window("test-popup-wants");
    expect(&window).to_be_shown();
    assert!(!demanded_by_the_popup_window(&shell), "closed popup wants");

    window.id("open").click();
    expect(window.id("popup")).to_be_visible();
    eventually("the popup's read to count", || {
        demanded_by_the_popup_window(&shell)
    });

    window.id("outside").click();
    eventually("the popup's read to go with it", || {
        !demanded_by_the_popup_window(&shell)
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_popup_reads_data_while_it_is_open_and_escape_ends_it() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/popup-wants"));
    let window = shell.window("test-popup-wants");
    expect(&window).to_be_shown();

    window.id("open").click();
    eventually("the popup's read to count", || {
        demanded_by_the_popup_window(&shell)
    });

    shell.keyboard().key("Escape");
    eventually("the popup's read to go with it", || {
        !demanded_by_the_popup_window(&shell)
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_notification_the_config_posts_shows_as_a_banner_and_dismissing_its_group_removes_it() {
    let shell = Shell::start(SHELL, repo("examples/features/notifications"));
    let list = shell.window("test-notifications");
    expect(list.id("status")).to_have_text("serving, 0 banners of 0");

    list.role("button").with_label("notify").click();
    expect(list.id("entry")).to_have_text("[banner] atria: From the config");
    expect(list.id("status")).to_have_text("serving, 1 banners of 1");

    list.role("button").with_label("dismiss group").click();
    expect(list.id("entry")).to_have_count(0);
}

/// The `value` and `category` hints of an application's notification reach the config.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_notifications_progress_and_category_hints_reach_the_config() {
    let shell = Shell::start(SHELL, repo("examples/features/notifications"));
    let list = shell.window("test-notifications");
    shell.wait_until_available("Notifications");
    let answers = shell.dir().join("notify-answer");
    let args = [
        "-h",
        "int:value:40",
        "-h",
        "string:category:im.received",
        "e2e progress",
    ];
    assert!(notify(&args, &answers).wait().expect("waiting").success());
    expect(list.id("detail")).to_have_text("40% im.received");
}

/// The server the config places shows at most `max-banners` banners: the next one waits.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_banner_past_the_configured_limit_waits() {
    let shell = Shell::start(SHELL, repo("examples/features/notifications"));
    let list = shell.window("test-notifications");
    for _ in 0..3 {
        list.role("button").with_label("notify").click();
    }
    expect(list.id("status")).to_have_text("serving, 2 banners of 3");
}

/// A banner that leaves stays in `Notifications.banners` as a leaving row for the linger the shown
/// window wished, though the notification is out of the history at once.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_dismissed_banner_stays_as_a_leaving_row_for_the_linger() {
    let shell = Shell::start(SHELL, repo("examples/features/notifications"));
    let list = shell.window("test-notifications");
    list.role("button").with_label("notify").click();
    expect(list.id("banner-row")).to_have_text("[showing] From the config");

    list.role("button").with_label("dismiss").click();
    expect(list.id("entry")).to_have_count(0);
    expect(list.id("banner-row")).to_have_text("[leaving] From the config");
    expect(list.id("banner-row")).to_have_count(0);
}

/// A program that calls `org.freedesktop.ScreenSaver.Inhibit` on the session's bus and stays on
/// it, as a player does, shows in `Idle.inhibitors` and holds the idle rows at "active"; ending the
/// inhibitor, or leaving the bus, ends it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_screen_saver_inhibitor_shows_and_ends_with_its_client() {
    const NAME: &str = "org.freedesktop.ScreenSaver";
    const PATH: &str = "/org/freedesktop/ScreenSaver";
    let shell = Shell::start(SHELL, repo("examples/features/idle"));
    let watch = shell.window("test-idle");
    expect(watch.id("inhibit-state")).to_have_text("not inhibited");
    // the session has no input: the 2 s row turns idle
    expect(watch.id("timeout-2")).to_have_text("2 s: idle");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let client = zbus::Connection::session().await.expect("session bus");
        let cookie: u32 = client
            .call_method(Some(NAME), PATH, Some(NAME), "Inhibit", &("mpv", "a video"))
            .await
            .expect("Inhibit")
            .body()
            .deserialize()
            .expect("a cookie");
        expect(watch.id("inhibit-state")).to_have_text("inhibited by mpv");
        expect(watch.id("timeout-2")).to_have_text("2 s: active");

        client
            .call_method(Some(NAME), PATH, Some(NAME), "UnInhibit", &(cookie,))
            .await
            .expect("UnInhibit");
        expect(watch.id("inhibit-state")).to_have_text("not inhibited");
        expect(watch.id("timeout-2")).to_have_text("2 s: idle");

        client
            .call_method(
                Some(NAME),
                PATH,
                Some(NAME),
                "Inhibit",
                &("firefox", "a video"),
            )
            .await
            .expect("Inhibit");
        expect(watch.id("inhibit-state")).to_have_text("inhibited by firefox");
        client.close().await.expect("closing the connection");
    });
    expect(watch.id("inhibit-state")).to_have_text("not inhibited");
}

/// `User` is the account of the shell's uid (the test machine's is in `/etc/passwd`), and
/// `System.host-name` the kernel's hostname.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn user_and_the_host_name_are_the_accounts_and_the_kernels() {
    let status = fs::read_to_string("/proc/self/status").expect("status");
    let uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|rest| rest.split_whitespace().next())
        .expect("a uid")
        .to_owned();
    let passwd = fs::read_to_string("/etc/passwd").expect("passwd");
    let (login, comment) = passwd
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .find(|fields| fields.get(2) == Some(&uid.as_str()))
        .map(|fields| {
            (
                fields[0].to_owned(),
                fields.get(4).copied().unwrap_or("").to_owned(),
            )
        })
        .expect("the uid's account");
    let name = comment
        .split(',')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(&login)
        .to_owned();
    let host = fs::read_to_string("/proc/sys/kernel/hostname").expect("hostname");

    let shell = Shell::start(SHELL, repo("examples/features/user"));
    let card = shell.window("test-user");
    expect(card.id("user-id")).to_have_text(&login);
    expect(card.id("user-name")).to_have_text(&name);
    expect(card.id("user-host")).to_have_text(host.trim());
}

/// Sets the fake backlight's brightness, a step of 0 to 400, and sends the uevent the kernel does:
/// what a brightness key does.
fn set_backlight(session: &Session, step: u32) {
    session.fakes().backlight().set("intel_backlight", step);
}

/// A window sets the keyboard backlight through logind, which writes the LED, and shows what the
/// service read back from it: the leds class sends no uevent, so the read is the service's own.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_keyboard_backlight_set_from_a_window_is_read_back() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo("examples/features/backlight"));
    let window = shell.window("test-backlight");
    expect(window.id("keyboard")).to_have_text("keyboard 0%");

    window.role("button").with_label("keyboard to full").click();
    expect(window.id("keyboard")).to_have_text("keyboard 100%");
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn an_osd_shows_on_a_brightness_or_volume_change_and_hides_itself_after_its_countdown() {
    let session = Session::require();
    session.set_sink_volume(0.8);
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/osd"));
    let osd = shell.window("test-osd");
    expect(&shell.window("test-osd-bar")).to_be_shown();
    expect(&osd).to_be_hidden();
    wait(Duration::from_millis(500));
    expect(&osd).to_be_hidden();

    // a service's event is no IPC handler: `msg call` neither lists nor calls it
    let refused = atria_ipc::send(&atria_ipc::Request::Call {
        name: "backlight-screen-changed".into(),
        args: vec!["intel_backlight".into(), "0.5".into()],
        wait: false,
    });
    assert_matches!(
        refused,
        Ok(atria_ipc::Response::Error {
            code: atria_ipc::ErrorCode::UnknownHandler,
            ..
        })
    );
    wait(Duration::from_millis(300));
    expect(&osd).to_be_hidden();
    shell.wait_until_available("Audio");

    let opened = shell.opens(&osd, || set_backlight(&session, 80));
    shell.budget("the OSD opens on a brightness change", opened, OSD_OPENS);
    expect(&osd).to_be_shown();
    expect(osd.id("level")).to_have_text("20%");

    // 2000 ms on, a second change: without it the 3500 ms countdown would end before the check
    wait(Duration::from_millis(2000));
    set_backlight(&session, 120);
    wait(Duration::from_millis(2000));
    expect(&osd).to_be_shown();
    expect(osd.id("level")).to_have_text("30%");
    expect(&osd).to_be_hidden();

    // a volume change shows it too, with the volume
    session.set_sink_volume(0.4);
    expect(&osd).to_be_shown();
    expect(osd.id("volume-level")).to_have_text("40%");
    expect(&osd).to_be_hidden();
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_handler_reads_the_state_its_event_describes() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/event-order"));
    let bar = shell.window("test-event-order");
    shell.wait_until_available("Backlight");
    expect(bar.id("seen")).to_have_text("none");

    // the handler runs when the event arrives and reads `Backlight` then: a state that came after
    // the event would show the previous step (50%)
    set_backlight(&session, 80);
    expect(bar.id("seen")).to_have_text("20%");
    set_backlight(&session, 300);
    expect(bar.id("seen")).to_have_text("75%");
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_hidden_on_request_window_reads_current_state_in_a_shared_global_s_changed_handler() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/stale-shared"));
    let bar = shell.window("test-stale-bar");
    let panel = shell.window("test-stale-panel");
    set_backlight(&session, 100);
    expect(bar.id("level")).to_have_text("25%");
    expect(&panel).to_be_hidden();

    // the panel is hidden: the brightness changes while it is
    set_backlight(&session, 300);
    expect(bar.id("level")).to_have_text("75%");
    expect(&panel).to_be_hidden();

    // its `changed open` handler runs on the flip and must see 75%, not the 25% it was hidden at
    // (a copy that kept the value of its hiding would read 25%)
    shell.call("flip", &[]);
    expect(&panel).to_be_shown();
}

/// `State` outlives a reload and `Saved` a restart, in every window: the values of both are one
/// common property each, which the file on disk and the next process read back.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn state_survives_a_reload_and_saved_a_restart() {
    let state_home = tempfile::tempdir().expect("a state directory");
    let start = || {
        Shell::builder(SHELL, repo("examples/features/state"))
            .env("XDG_STATE_HOME", state_home.path().to_string_lossy())
            .start()
    };
    let shell = start();
    let bar = shell.window("test-state");
    expect(bar.id("clicks")).to_have_text("clicks this run: 0");
    expect(bar.id("total")).to_have_text("clicks ever: 0");
    shell.call("count", &[]);
    shell.call("count", &[]);
    expect(bar.id("clicks")).to_have_text("clicks this run: 2");
    expect(bar.id("total")).to_have_text("clicks ever: 2");

    shell.reload().unwrap();
    let bar = shell.window("test-state");
    expect(bar.id("clicks")).to_have_text("clicks this run: 2");
    expect(bar.id("total")).to_have_text("clicks ever: 2");
    shell.call("count", &[]);
    expect(bar.id("clicks")).to_have_text("clicks this run: 3");

    // the write comes a second after the last change
    let file = state_home.path().join("atria/saved.json");
    eventually("Saved to be written", || {
        fs::read_to_string(&file).is_ok_and(|text| text.contains("\"total\": 3"))
    });
    assert!(shell.quit(), "the shell ends on request");

    let shell = start();
    let bar = shell.window("test-state");
    expect(bar.id("clicks")).to_have_text("clicks this run: 0");
    expect(bar.id("total")).to_have_text("clicks ever: 3");
    drop(shell);
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_battery_warns_when_it_falls_below_a_level_and_at_startup_when_already_low() {
    let session = Session::require();
    let upower = session.fakes().upower();
    upower.battery(12, BatteryState::Discharging);
    {
        let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/battery"));
        let window = shell.window("test-battery");
        expect(window.id("warning")).to_have_text("none");
        wait(Duration::from_millis(500));
        expect(window.id("warning")).to_have_text("none");

        upower.battery(9, BatteryState::Discharging);
        expect(window.id("warning")).to_have_text("low at 10%");
    }

    upower.battery(5, BatteryState::Discharging);
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/battery"));
    expect(shell.window("test-battery").id("warning")).to_have_text("low at 10%");
}

/// `Media.position-every(interval)` takes no counter: the runtime asks again at the interval the
/// window reads (once a second in this config).
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_media_position_advances_with_its_rate_ask_though_the_binding_passes_no_counter() {
    let shell = Shell::start(SHELL, repo("examples/features/media"));
    let panel = shell.window("test-media");
    expect(&panel).to_be_shown();
    let position = panel.id("active-position");
    let seconds = || position.text().trim_end_matches(" s").parse::<u32>().ok();
    eventually("a position shows", || seconds().is_some());
    let first = seconds();
    eventually("the position moves on", || seconds() > first);
}

const NAVIGATION: &str = "crates/runtime/atria/tests/e2e/key-navigation";

/// The window with `key-navigation`, shown and holding the keyboard.
fn navigated(shell: &Shell) -> atria_e2e::Window {
    let window = shell.window("test-key-navigation");
    shell.opens(&window, || shell.show("test-key-navigation"));
    window
}

/// Presses `keys` in order, each by its keysym.
fn press(shell: &Shell, keys: &[&str]) {
    for key in keys {
        shell.keyboard().key(key);
    }
}

/// The cursor reaches rows a `Flickable` has scrolled out of view, and the list scrolls to keep
/// its row in view; a row with `visible: false` is skipped, and a button a plain clipping
/// `Rectangle` hides is never reached.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_cursor_reaches_rows_a_list_has_scrolled_away_and_not_what_a_clip_hides() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = shell.window("test-key-navigation-list");
    shell.opens(&window, || shell.show("test-key-navigation-list"));
    let at = window.id("cursor-at");
    let scroll = || -> f32 { window.id("viewport-y").text().parse().unwrap_or(f32::NAN) };

    // the first arrow places the cursor on `above`; Down from it enters the list
    shell.keyboard().key("Down");
    expect(at.clone()).to_have_text("above");
    let rows = (1..=20_u8).filter(|row| *row != 4);
    for row in rows.clone() {
        shell.keyboard().key("Down");
        expect(at.clone()).to_have_text(&format!("r{row}"));
        // the row is inside the list's 160 points
        let top = 34.0 * f32::from(row - 1);
        eventually("the list to show the cursor's row", || {
            (-scroll()..=-scroll() + 130.0).contains(&top)
        });
    }
    assert!(
        scroll() < -500.0,
        "the list scrolled to its end: {}",
        scroll()
    );

    // at the last row, Down leaves the list
    shell.keyboard().key("Down");
    expect(at.clone()).to_have_text("below");

    // and Up comes back through every row
    for row in rows.rev() {
        shell.keyboard().key("Up");
        expect(at.clone()).to_have_text(&format!("r{row}"));
    }
    shell.keyboard().key("Up");
    expect(at.clone()).to_have_text("above");

    // `outside` lies beyond its clipping Rectangle: from `inside`, Down finds nothing there
    shell.keyboard().key("Right");
    expect(at.clone()).to_have_text("inside");
    // Left is the key after it: from `inside` it leads to the list's first row, from `outside` it
    // wouldn't
    press(&shell, &["Down", "Left"]);
    expect(at.clone()).to_have_text("r1");
}

/// The first arrow places the cursor on the top-left element and does nothing else; the others
/// move it to the nearest element in their direction, and where nothing lies that way it stays.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn arrows_place_the_cursor_and_move_it_to_the_nearest_element() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = navigated(&shell);
    let at = window.id("cursor-at");
    expect(at.clone()).to_have_text("");
    expect(window.id("cursor-visible")).to_have_text("hidden");

    // with no cursor, Return and Space are nobody's: they go on to Slint
    press(&shell, &["Return", "space"]);
    shell.keyboard().key("Right");
    expect(at.clone()).to_have_text("a");
    expect(window.id("cursor-visible")).to_have_text("visible");
    expect(window.id("log")).to_have_text("");

    // each step is read before the next key, and a refused one is told by the key after it
    for (key, wanted) in [("Right", "b"), ("Right", "c"), ("Right", "open")] {
        shell.keyboard().key(key);
        expect(at.clone()).to_have_text(wanted);
    }
    // `e` is in line with `open`; `c`, nearer by centre, is a row up
    press(&shell, &["Right", "Left"]);
    expect(at.clone()).to_have_text("e");
    for (key, wanted) in [
        ("Up", "b"),
        ("Right", "c"),
        ("Left", "b"),
        ("Down", "e"),
        ("Down", "slider"),
        ("Up", "e"),
        ("Up", "b"),
    ] {
        shell.keyboard().key(key);
        expect(at.clone()).to_have_text(wanted);
    }
    press(&shell, &["Up", "Left"]);
    expect(at).to_have_text("a");
    assert_eq!(window.id("log").text(), "", "moving activates nothing");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn return_and_space_activate_the_element_under_the_cursor() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = navigated(&shell);
    press(&shell, &["Right", "Right", "Return"]);
    expect(window.id("log")).to_have_text("b");
    press(&shell, &["Down", "space"]);
    expect(window.id("log")).to_have_text("be");
    press(&shell, &["Return", "Left", "space"]);
    expect(window.id("log")).to_have_text("beed");
    expect(window.id("cursor-at")).to_have_text("d");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn left_and_right_step_a_slider_under_the_cursor() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = navigated(&shell);
    press(&shell, &["Right", "Down", "Down"]);
    expect(window.id("cursor-at")).to_have_text("slider");
    expect(window.id("level")).to_have_text("50");
    press(&shell, &["Right", "Right"]);
    expect(window.id("level")).to_have_text("60");
    press(&shell, &["Left"]);
    expect(window.id("level")).to_have_text("55");
    expect(window.id("cursor-at")).to_have_text("slider");
    // up moves away, and the slider's value stands
    press(&shell, &["Up"]);
    expect(window.id("cursor-at")).to_have_text("e");
    expect(window.id("level")).to_have_text("55");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_focused_text_field_keeps_its_arrows() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = navigated(&shell);
    shell.keyboard().key("Right");
    expect(window.id("cursor-at")).to_have_text("a");
    let field = window.id("field");
    field.click();
    shell.keyboard().type_text("ab");
    press(&shell, &["Left"]);
    shell.keyboard().type_text("X");
    expect(field).to_have_text("aXb");
    press(&shell, &["Right", "Return"]);
    shell.keyboard().type_text("Y");
    expect(window.id("field")).to_have_text("aXbY");
    assert_eq!(window.id("cursor-at").text(), "a");
    assert_eq!(window.id("log").text(), "");
}

/// While a popup is open the cursor is confined to its elements, and a closed popup returns it to
/// the window below, which places it again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_open_popup_confines_the_cursor_to_its_elements() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = navigated(&shell);
    let at = window.id("cursor-at");
    press(&shell, &["Right", "Right", "Right", "Right"]);
    expect(at.clone()).to_have_text("open");
    shell.keyboard().key("Return");
    expect(window.id("p1")).to_be_visible();

    for (key, wanted) in [("Down", "p1"), ("Down", "p2")] {
        shell.keyboard().key(key);
        expect(at.clone()).to_have_text(wanted);
    }
    // nothing below, and `e` beside it is out of reach
    press(&shell, &["Down", "Right", "Up", "Down", "Left"]);
    expect(at.clone()).to_have_text("p2");
    shell.keyboard().key("Return");
    expect(window.id("log")).to_have_text("p2");

    // the popup's surface goes a moment after the key: until then it still takes keys
    shell.keyboard().key("Escape");
    expect(window.id("p1")).to_have_count(0);
    shell.keyboard().key("Right");
    expect(at).to_have_text("a");
}

/// A controller's D-pad and confirm drive key navigation in a window that takes the keyboard,
/// through `pad-key`'s keys, and back is Escape.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_controllers_dpad_moves_the_cursor_and_confirm_and_back_act_on_it() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    // the seat has a keyboard only while an input device exists: a modifier makes the kit's, and
    // nothing reacts to it
    shell.keyboard().key("Shift_L");
    let window = navigated(&shell);
    let at = window.id("cursor-at");
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the shell to see a controller", || {
        window.id("pad-count").text() != "0"
    });

    pad.tap(PadButton::Down);
    expect(at.clone()).to_have_text("a");
    expect(window.id("cursor-visible")).to_have_text("visible");
    pad.tap(PadButton::Down);
    expect(at.clone()).to_have_text("d");
    pad.tap(PadButton::Cross);
    expect(window.id("log")).to_have_text("d");

    pad.tap(PadButton::Right);
    pad.tap(PadButton::Right);
    expect(at.clone()).to_have_text("open");
    pad.tap(PadButton::Cross);
    expect(window.id("p1")).to_be_visible();
    pad.tap(PadButton::Circle);
    expect(window.id("p1")).to_have_count(0);
}

const PAD_DESKTOP: &str = "crates/runtime/atria/tests/e2e/pad-desktop";

/// Desktop mode's pointer and keyboard are Wayland virtual devices of the session's sway: the
/// left stick moves the real pointer over the window, R2 clicks it, cross is Return in the window
/// that has the keyboard, and turning desktop mode off lets go of a held button.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn desktop_mode_moves_the_pointer_clicks_and_types_in_the_window_under_it() {
    let shell = Shell::builder(SHELL, repo(PAD_DESKTOP))
        .env("WAYLAND_DEBUG", "1")
        .start();
    let window = shell.window("test-pad-desktop");
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the shell to see a controller", || {
        window.id("pad-count").text() != "0"
    });
    window.id("desktop-on").activate();
    expect(window.id("desktop")).to_have_text("on");
    // the pointer starts over the window, left of where the stick takes it
    shell.pointer().move_to(100, 250);
    let at = || window.id("pointer-x").text().parse::<i32>().unwrap_or(-1);
    eventually("the pointer to be over the window", || at() == 100);

    pad.stick(1.0, 0.0);
    eventually("the stick to move the pointer", || at() > 250);
    pad.stick(0.0, 0.0);

    pad.press(PadButton::R2);
    expect(window.id("button")).to_have_text("down");
    pad.release(PadButton::R2);
    expect(window.id("button")).to_have_text("up");
    expect(window.id("clicks")).to_have_text("1");

    pad.tap(PadButton::Cross);
    expect(window.id("keys")).to_have_text("return ");
    pad.tap(PadButton::Up);
    expect(window.id("keys")).to_have_text("return up ");

    // off releases the button held, and the pointer is the user's alone again
    pad.press(PadButton::R2);
    expect(window.id("button")).to_have_text("down");
    window.id("desktop-off").activate();
    expect(window.id("desktop")).to_have_text("off");
    expect(window.id("button")).to_have_text("up");
    let stopped = at();
    pad.stick(1.0, 0.0);
    wait(Duration::from_millis(300));
    assert_eq!(at(), stopped, "the pointer moved with desktop mode off");
}

/// The pad's keyboard is another keyboard of the seat, so sway tells the window its keymap again
/// and its modifiers (none) when a pad key comes, and the real keyboard's again at its next key:
/// the keys of both reach the window in order, and a held Shift is back with the next real key.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn typing_goes_on_after_a_pad_key_and_a_held_modifier_returns_with_the_next_real_key() {
    let shell = Shell::start(SHELL, repo(PAD_DESKTOP));
    let window = shell.window("test-pad-desktop");
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the shell to see a controller", || {
        window.id("pad-count").text() != "0"
    });
    shell.keyboard().press("Shift_L");
    expect(window.id("modifiers")).to_have_text("shift");
    window.id("desktop-on").activate();
    expect(window.id("desktop")).to_have_text("on");

    pad.tap(PadButton::Cross);
    expect(window.id("keys")).to_have_text("return ");
    shell.keyboard().key("Escape");
    expect(window.id("keys")).to_have_text("return escape ");
    expect(window.id("modifiers")).to_have_text("shift");
    pad.tap(PadButton::Cross);
    expect(window.id("keys")).to_have_text("return escape return ");
    shell.keyboard().key("Escape");
    expect(window.id("keys")).to_have_text("return escape return escape ");
    expect(window.id("modifiers")).to_have_text("shift");
    shell.keyboard().release("Shift_L");
    expect(window.id("modifiers")).to_have_text("none");
}

const PAD_WISHES: &str = "crates/runtime/atria/tests/e2e/pad-wishes";

/// Desktop mode keeps the controller's keys in the shell while any shown window places `PadKeysToShell`: one
/// window going away (the wheel closing) doesn't send them to the applications while another
/// (the keyboard) is still shown, and the last one going does.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_keys_stay_in_the_shell_until_the_last_window_that_places_the_element_is_hidden() {
    let shell = Shell::start(SHELL, repo(PAD_WISHES));
    let keys = shell.window("test-pad-wishes-keys");
    let keyboard = shell.window("test-pad-wishes-keyboard");
    // the seat has a keyboard only while an input device exists
    shell.keyboard().key("Shift_L");
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the shell to see a controller", || {
        keys.id("pad-count").text() != "0"
    });
    keys.id("desktop-on").activate();
    // the virtual devices come a moment after the switch: a key before them goes nowhere
    expect(keys.id("desktop")).to_have_text("on");

    // with nothing shown that wants the keys they go to the applications
    pad.tap(PadButton::Right);
    expect(keys.id("keys")).to_have_text("right ");
    shell.show("test-pad-wishes-wheel");
    shell.show("test-pad-wishes-keyboard");
    // the placed elements count once their windows have drawn
    eventually("both windows to count for the keys", || {
        demanded_by(&shell, "Pad")
            .iter()
            .filter(|window| window.starts_with("test-pad-wishes-"))
            .count()
            == 2
    });
    pad.tap(PadButton::Right);
    expect(keyboard.id("calls")).to_have_text("right ");
    shell.hide("test-pad-wishes-wheel");
    eventually("the wheel to stop counting", || {
        demanded_by(&shell, "Pad")
            .iter()
            .all(|window| window != "test-pad-wishes-wheel")
    });
    pad.tap(PadButton::Right);
    expect(keyboard.id("calls")).to_have_text("right right ");
    wait(Duration::from_millis(300));
    expect(keys.id("keys")).to_have_text("right ");

    shell.hide("test-pad-wishes-keyboard");
    eventually("the keyboard to stop counting", || {
        demanded_by(&shell, "Pad")
            .iter()
            .all(|window| window != "test-pad-wishes-keyboard")
    });
    pad.tap(PadButton::Right);
    expect(keys.id("keys")).to_have_text("right right ");
}

const PAD_ACCEPT: &str = "crates/runtime/atria/tests/e2e/pad-accept";

/// A `pad-key` handler that returns `EventResult.accept` takes the key: the window with the
/// keyboard gets none. One that rejects, as one that declares no return type does, leaves it to
/// reach that window as a key.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_pad_key_handler_that_accepts_takes_the_key_and_one_that_rejects_leaves_it() {
    let shell = Shell::start(SHELL, repo(PAD_ACCEPT));
    let keys = shell.window("test-pad-accept-keys");
    let handler = shell.window("test-pad-accept-handler");
    // the seat has a keyboard only while an input device exists
    shell.keyboard().key("Shift_L");
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);
    eventually("the shell to see a controller", || {
        handler.id("pad-count").text() != "0"
    });

    pad.tap(PadButton::Right);
    expect(handler.id("calls")).to_have_text("right ");
    // the key would arrive within an event-loop iteration of the call
    pad.tap(PadButton::Cross);
    expect(handler.id("calls")).to_have_text("right confirm ");
    wait(Duration::from_millis(300));
    expect(keys.id("keys")).to_have_text("");

    handler.id("reject").activate();
    pad.tap(PadButton::Right);
    expect(keys.id("keys")).to_have_text("right ");
    pad.tap(PadButton::Cross);
    expect(keys.id("keys")).to_have_text("right return ");
    expect(handler.id("calls")).to_have_text("right confirm right confirm ");

    handler.id("accept").activate();
    pad.tap(PadButton::Cross);
    expect(handler.id("calls")).to_have_text("right confirm right confirm confirm ");
    wait(Duration::from_millis(300));
    expect(keys.id("keys")).to_have_text("right return ");
}

/// The example shell's on-screen keyboard is driven by a controller: the D-pad moves its
/// highlight, cross presses the key under it, and circle hides it, without the launcher that has
/// the text field getting the keys (Return would run its command and hide it).
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_controller_moves_over_the_on_screen_keyboard_and_presses_its_keys() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let launcher = shell.window("atria-launcher");
    let keyboard = shell.window("keyboard");
    shell.show("atria-launcher");
    expect(&launcher).to_be_shown();
    let pad = shell.fakes().pad();
    pad.plug(PadKind::Playstation);

    launcher.label("command").tap();
    expect(&keyboard).to_be_shown();
    expect(&launcher).to_have_keyboard();

    pad.tap(PadButton::Right);
    pad.tap(PadButton::Right);
    pad.tap(PadButton::Cross);
    expect(launcher.label("command")).to_have_text("e");
    expect(&launcher).to_be_shown();
    expect(&keyboard).to_be_shown();

    // L1 is the keyboard's backspace
    pad.tap(PadButton::L1);
    expect(launcher.label("command")).to_have_text("");

    pad.tap(PadButton::Circle);
    expect(&keyboard).to_be_hidden();
}

/// A narrow button beside a wide one is reached by Right and Left although a wider element lies
/// closer by centre, up and to the side.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_arrow_prefers_the_neighbour_in_line_over_an_element_off_the_axis() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = shell.window("test-key-navigation-dropdown");
    shell.opens(&window, || shell.show("test-key-navigation-dropdown"));
    let at = window.id("dropdown-at");
    for (key, wanted) in [
        ("Right", "on"),
        ("Down", "forget"),
        ("Left", "untrust"),
        ("Right", "forget"),
    ] {
        shell.keyboard().key(key);
        expect(at.clone()).to_have_text(wanted);
    }
}

/// Down from a narrow header reaches the short row beside its column, not the wide row below it
/// that overlaps the header: vertically the element in line wins only when it is nearer.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn down_reaches_a_nearer_row_beside_the_column_before_a_wide_one_in_line() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = shell.window("test-key-navigation-dropdown");
    shell.opens(&window, || shell.show("test-key-navigation-dropdown"));
    let at = window.id("dropdown-at");
    for (key, wanted) in [("Right", "on"), ("Right", "mute"), ("Down", "short")] {
        shell.keyboard().key(key);
        expect(at.clone()).to_have_text(wanted);
    }
}

/// A handler that swaps the window's content and calls `KeyNavigation.reset()` restarts the cursor: the
/// next arrow places it on the new content's first element, not from the old one's last rectangle.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn cursor_reset_restarts_the_cursor_when_the_content_switches() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = shell.window("test-key-navigation-switch");
    shell.opens(&window, || shell.show("test-key-navigation-switch"));
    let at = window.id("switch-at");
    press(&shell, &["Down", "Down"]);
    expect(at.clone()).to_have_text("swap");
    shell.keyboard().key("Return");
    expect(window.id("first")).to_be_visible();
    expect(at.clone()).to_have_text("");
    shell.keyboard().key("Down");
    expect(at).to_have_text("first");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_without_key_navigation_gets_its_keys_as_before() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = shell.window("test-key-navigation-plain");
    shell.opens(&window, || shell.show("test-key-navigation-plain"));
    press(&shell, &["Right", "Return", "Right"]);
    expect(window.id("plain-keys")).to_have_text("rnr");
    assert_eq!(window.id("plain-cursor-at").text(), "");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_pointer_hides_the_cursor_and_a_hide_clears_it() {
    let shell = Shell::start(SHELL, repo(NAVIGATION));
    let window = navigated(&shell);
    let (at, visible) = (window.id("cursor-at"), window.id("cursor-visible"));
    press(&shell, &["Right", "Right"]);
    expect(at.clone()).to_have_text("b");
    expect(visible.clone()).to_have_text("visible");

    // entering the window is no motion in it; the next move is
    window.id("e").hover();
    window.id("c").hover();
    expect(visible.clone()).to_have_text("hidden");
    expect(at.clone()).to_have_text("b");
    // the next key moves from where the cursor was and shows it again
    shell.keyboard().key("Right");
    expect(at.clone()).to_have_text("c");
    expect(visible.clone()).to_have_text("visible");

    shell.hide("test-key-navigation");
    expect(&window).to_be_hidden();
    shell.opens(&window, || shell.show("test-key-navigation"));
    expect(at).to_have_text("");
    expect(visible).to_have_text("hidden");
}

/// A window that closes while a layer surface holds the keyboard (a launcher, a popup menu) leaves
/// sway with the workspace focused and no window once the layer lets go; the service focuses the
/// window that was next.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_next_window_is_focused_when_the_focused_one_closes_under_a_layer_surface() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("examples/features/compositor"));
    let strip = shell.window("test-compositor");
    let _one = session.open_window("under one");
    expect(strip.id("count")).to_have_text("1 windows");
    let _two = session.open_window("under two");
    expect(strip.id("count")).to_have_text("2 windows");
    eventually("the second window to have the focus", || {
        session.focused_window().as_deref() == Some("under two")
    });

    let overlay = session.open_overlay("test-under-layer");
    eventually("the layer surface to have the keyboard", || {
        session.focused_window().is_none()
    });
    session.swaymsg(&["[title=\"under two\"] kill"]);
    expect(strip.id("count")).to_have_text("1 windows");
    drop(overlay);
    eventually("the other window to be focused", || {
        session.focused_window().as_deref() == Some("under one")
    });
}

/// sway sends no event when a layer surface's exclusive zone changes the workspaces' rectangles,
/// and the config never calls `Sway.refresh()`: the shell's own surfaces' zones are what the
/// runtime reads the compositor again for, when each takes effect and when one goes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_workspace_area_follows_the_exclusive_zones_of_the_shells_own_bars_without_a_refresh() {
    let session = Session::require();
    let _outputs = session.keep_outputs();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/exclusive-zone"));
    let heights = |zones: i32| {
        for name in session.outputs() {
            let (_, _, _, height) = session.output_rect_of(&name);
            expect(shell.window("test-zone-bar").on_output(&name).id("height"))
                .to_have_text(&(height - zones).to_string());
        }
    };
    heights(40);

    shell.show("test-zone-dock");
    heights(70);
    shell.hide("test-zone-dock");
    heights(40);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn compositor_lists_windows_by_the_captures_ids_focuses_by_a_click_and_switches_workspaces() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("examples/features/compositor"));
    let strip = shell.window("test-compositor");
    expect(strip.id("count")).to_have_text("0 windows");

    // one at a time: two clients mapping together could reach sway in either order
    let _one = session.open_window("compositor one");
    expect(strip.id("count")).to_have_text("1 windows");
    let _two = session.open_window("compositor two");
    expect(strip.id("count")).to_have_text("2 windows");
    // the window opened last has the focus, so it is first
    expect(strip.id("window-title-0")).to_have_text("compositor two");
    expect(strip.id("window-focused-0")).to_have_text("focused");
    expect(strip.id("window-workspace-0")).to_have_text("1");

    // the same identifiers Capture lists
    let texts = |prefix: &str| -> BTreeSet<String> {
        (0..2)
            .map(|index| strip.id(&format!("{prefix}-{index}")).text())
            .collect()
    };
    let ids = texts("window-id");
    expect(strip.id("capture-id-1")).to_be_visible();
    assert_eq!(ids, texts("capture-id"));
    assert!(ids.iter().all(|id| !id.starts_with("sway:")), "{ids:?}");

    // a click on the other window focuses it and moves it to the front of the list
    strip.id("focus-1").click();
    expect(strip.id("window-title-0")).to_have_text("compositor one");
    expect(strip.id("window-focused-0")).to_have_text("focused");

    // a workspace that doesn't exist yet, then back to the one with the windows
    expect(strip.id("focused-workspace")).to_have_text("1");
    strip.id("go-2").click();
    expect(strip.id("focused-workspace")).to_have_text("2");
    strip.id("workspace-1").click();
    expect(strip.id("focused-workspace")).to_have_text("1");
    expect(strip.id("window-focused-0")).to_have_text("focused");

    // close asks the focused window to close, and only it
    strip.id("close-0").click();
    expect(strip.id("count")).to_have_text("1 windows");
    expect(strip.id("window-title-0")).to_have_text("compositor two");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn compositor_floats_fullscreens_and_moves_a_window_by_its_id() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("examples/features/compositor"));
    let strip = shell.window("test-compositor");
    let _window = session.open_window("compositor actions");
    expect(strip.id("count")).to_have_text("1 windows");
    expect(strip.id("window-floating-0")).to_have_text("tiled");
    expect(strip.id("window-fullscreen-0")).to_have_text("windowed");

    // each callback sets a state, and the change event shows it
    strip.id("float-0").click();
    expect(strip.id("window-floating-0")).to_have_text("floating");
    strip.id("float-0").click();
    expect(strip.id("window-floating-0")).to_have_text("tiled");
    strip.id("fullscreen-0").click();
    expect(strip.id("window-fullscreen-0")).to_have_text("fullscreen");
    strip.id("fullscreen-0").click();
    expect(strip.id("window-fullscreen-0")).to_have_text("windowed");

    // moved to workspace 2 without following it: the focused workspace stays
    expect(strip.id("window-workspace-0")).to_have_text("1");
    strip.id("move-0").click();
    expect(strip.id("window-workspace-0")).to_have_text("2");
    expect(strip.id("focused-workspace")).to_have_text("1");

    // a client ends with its window, which the next test mustn't find: one that is hidden on
    // another workspace hears nothing but the close
    strip.id("close-0").click();
    expect(strip.id("count")).to_have_text("0 windows");
}

/// The kit's virtual keyboard keeps the keymap it uploaded (us), so `input type:keyboard
/// xkb_layout "us,de"` doesn't give it a second layout and the headless session can't show a
/// switch; sway sends no `input` event when a virtual keyboard appears either, only when it goes.
/// What it shows is the layouts read at the start and again when the keyboard is removed. The
/// switch and a layout change are tested against the fake socket (`atria-sway`'s service
/// tests).
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_keyboard_layouts_are_read_from_sway_and_the_bar_shows_a_choice_only() {
    let session = Session::require();
    // the keyboard exists before the shell starts: its layouts are in the first read
    session.keyboard().key("Shift_L");
    let strip_shell = Shell::start(SHELL, repo("examples/features/compositor"));
    let strip = strip_shell.window("test-compositor");
    expect(strip.id("layout-count")).to_have_text("1 layouts");
    expect(strip.id("layout-name")).to_have_text("English (US)");
    // switching to the next of one layout stays on it
    strip.id("layout-next").click();
    expect(strip.id("layout-name")).to_have_text("English (US)");

    // sway's `removed` event for the keyboard: no layouts, none active
    session.keyboard().unplug();
    expect(strip.id("layout-count")).to_have_text("0 layouts");
    expect(strip.id("layout-name")).to_have_text("unknown");
    strip_shell.kill();

    // the bar draws a layout chip only while there is more than one layout
    session.keyboard().key("Shift_L");
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let bar = shell.window("atria-bar");
    expect(bar.label("notification centre")).to_be_visible();
    expect(bar.label("keyboard layout")).to_have_count(0);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The example shell in a directory of its own, with `settings` as its `settings.toml`.
fn example_shell_with(settings: &str) -> tempfile::TempDir {
    let config = tempfile::tempdir().unwrap();
    copy_tree(&repo("tests/e2e-shell"), config.path());
    fs::write(config.path().join("settings.toml"), settings).unwrap();
    config
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_dock_shows_windows_focuses_cycles_closes_and_launches_a_pinned_application() {
    let session = Session::require();
    let data = applications(&[("e2e-dock-pinned.desktop", "Pinned Pal")]);
    let marker = marker(&data, "e2e-dock-pinned.desktop");
    let config = example_shell_with("[dock]\npinned = [\"e2e-dock-pinned\"]\nautohide = false\n");
    let shell = start_in(config.path(), &data);
    let dock = shell.window("atria-dock");
    dock.wait_until_listed();

    // the pinned application is there, named from its desktop entry, with no dot
    let pinned = dock.id("dock-e2e-dock-pinned");
    expect(dock.id("dock-e2e-dock-pinned")).to_be_visible();
    expect(dock.id("dock-e2e-dock-pinned")).to_have_text("Pinned Pal");
    assert_eq!(pinned.element().description, "");

    // two applications, the first with two windows; the last opened has the focus
    let described = |app: &str| dock.id(&format!("dock-{app}"));
    let state = |app: &str| described(app).element().description;
    let _first = session.open_window_as("e2e-dock-one", "one a");
    eventually("the first application in the dock", || {
        dock.id("dock-e2e-dock-one").count() == 1
    });
    // one at a time: two clients mapping together could reach sway in either order
    let _second = session.open_window_as("e2e-dock-one", "one b");
    eventually("the application's second window", || {
        described("e2e-dock-one").element().value == "2"
    });
    let _other = session.open_window_as("e2e-dock-two", "two");
    eventually("the last window's application to be focused", || {
        state("e2e-dock-two") == "focused"
    });
    assert_eq!(state("e2e-dock-one"), "running");

    // a click focuses the application's most recent window; the next one rotates to its least recent
    described("e2e-dock-one").click();
    eventually("a click to focus the application", || {
        state("e2e-dock-one") == "focused"
    });
    assert_eq!(state("e2e-dock-two"), "running");
    let front = |row: usize| dock.id(&format!("dock-window-e2e-dock-one-{row}"));
    described("e2e-dock-one").click_with(Button::Right);
    expect(front(0)).to_have_text("one b");
    assert_eq!(front(0).element().description, "focused");
    // the menu is a popup the pointer can't be placed on (its elements are placed in the popup, not
    // in the dock's window), so its buttons take the default action
    front(0).activate();
    expect(front(0)).to_be_absent();
    described("e2e-dock-one").click();
    described("e2e-dock-one").click_with(Button::Right);
    expect(front(0)).to_have_text("one a");
    assert_eq!(front(0).element().description, "focused");

    // the menu's close button asks that window to close, and only it
    dock.id("dock-close-e2e-dock-one-0").activate();
    expect(front(1)).to_be_absent();
    described("e2e-dock-one").click_with(Button::Right);
    expect(front(0)).to_have_text("one b");
    dock.id("dock-close-e2e-dock-one-0").activate();
    expect(described("e2e-dock-one")).to_be_absent();
    // the menu's popup held the keyboard while the window closed: the service focuses the next
    // window, which sway doesn't do under a layer surface
    eventually("the other application to be focused", || {
        state("e2e-dock-two") == "focused"
    });

    // a pinned application that isn't running is launched by its icon
    assert!(!marker.exists());
    pinned.click();
    eventually("the pinned application to leave its marker", || {
        marker.exists()
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_dock_slides_away_under_a_tiled_window_and_returns_for_the_pointer() {
    // the dock is 72 px high: its content is at the top and slides until 2 px of it are left
    const SHOWN: f64 = 1.0;
    const HIDDEN: f64 = 69.0;
    let session = Session::require();
    let config = example_shell_with("[dock]\npinned = [\"e2e-dock-pinned\"]\n");
    let shell = Shell::start(SHELL, config.path());
    let dock = shell.window("atria-dock");
    dock.wait_until_listed();
    let content = || dock.id("dock").element().y;
    assert!(content() < SHOWN, "a dock with nothing over it is shown");

    // a tiled window reaches the bottom edge: the dock is below the screen but for its strip
    let _window = session.open_window_as("e2e-dock-one", "covering");
    eventually("the dock to slide out", || content() > HIDDEN);

    // the pointer on the strip brings it back, and leaving it sends it away again
    dock.id("dock").hover_at(0.5, 0.0);
    eventually("the dock to slide back for the pointer", || {
        content() < SHOWN
    });
    // a pointer that parked on the edge and doesn't move again keeps it shown
    for _ in 0..4 {
        wait(Duration::from_millis(300));
        assert!(
            content() < SHOWN,
            "the dock left under a pointer that didn't move"
        );
    }
    shell.pointer().move_to(5, 500);
    eventually("the dock to slide out again", || content() > HIDDEN);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_consent_window_ignores_return_until_it_is_armed() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/consent"));
    let window = shell.window("test-consent");
    let state = window.id("state");
    expect(&window).to_be_hidden();

    // a Return straight after the first frame is dropped
    shell.opens(&window, || shell.show("test-consent"));
    expect(state.clone()).to_have_text("waiting");
    shell.keyboard().key("Return");
    expect(window.id("ignored")).to_have_text("1");
    assert_eq!(window.id("acted").text(), "0");

    // half a second after the first frame it acts
    expect(state.clone()).to_have_text("armed");
    shell.keyboard().key("Return");
    expect(window.id("acted")).to_have_text("1");

    // a new request disarms it again while the window stays shown
    shell.call("next-request", &[]);
    shell.keyboard().key("Return");
    expect(window.id("ignored")).to_have_text("2");
    expect(state.clone()).to_have_text("armed");
    shell.keyboard().key("Return");
    expect(window.id("acted")).to_have_text("2");

    // hidden and shown again, it is disarmed again
    shell.hide("test-consent");
    expect(&window).to_be_hidden();
    shell.opens(&window, || shell.show("test-consent"));
    shell.keyboard().key("Return");
    expect(window.id("ignored")).to_have_text("3");
    expect(window.id("acted")).to_have_text("2");
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_panels_pairing_request_ignores_accept_until_it_is_armed() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    shell.opens(&panel, || shell.call("panel", &["bluetooth"]));

    // the fake phone asks to confirm a passkey when it is paired
    let device = "00:1A:7D:DA:71:13/D8:3A:DD:10:20:30";
    let accept = panel.id("bluetooth/accept");
    let paired = panel.id(&format!("bluetooth/forget/{device}"));
    expect(paired.clone()).to_be_absent();
    // activate acts at once, so the row Bluetooth fills in must be there
    let pair = panel.id(&format!("bluetooth/pair/{device}"));
    expect(pair.clone()).to_be_visible();
    pair.activate();
    expect(accept.clone()).to_be_visible();

    // an accept straight after the request appears is dropped
    accept.activate();
    wait(Duration::from_millis(200));
    expect(accept.clone()).to_be_visible();
    expect(paired.clone()).to_be_absent();

    // once armed it pairs the device
    eventually("the accept button to be armed", || accept.element().enabled);
    accept.activate();
    expect(paired).to_be_visible();
    expect(accept).to_be_absent();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_screen_share_chooser_needs_a_selection_and_waits_to_be_armed() {
    let shell = Shell::start(SHELL, repo("examples/features/chooser"));
    let window = shell.window("atria-chooser");
    let answers = shell.dir().join("chooser-answer");
    let mut call = Command::new(SHELL)
        .args(["msg", "call", "screencast-chooser"])
        .stdin(std::process::Stdio::null())
        .stdout(fs::File::create(&answers).expect("answer file"))
        .spawn()
        .expect("starting msg call");
    expect(&window).to_be_shown();
    let tile = window.role("button").with_label("HEADLESS-1");
    expect(tile).to_be_visible();

    // Return straight away, and after it is armed, answers nothing: no tile is selected
    shell.keyboard().key("Return");
    expect(window.id("armed")).to_have_text("ready");
    shell.keyboard().key("Return");
    wait(Duration::from_millis(300));
    assert!(call.try_wait().expect("waiting").is_none(), "answered");

    // an arrow selects the first tile, and Return answers
    shell.keyboard().key("Right");
    shell.keyboard().key("Return");
    eventually("the answer", || call.try_wait().ok().flatten().is_some());
    let answer = fs::read_to_string(&answers).expect("the answer");
    assert!(
        answer.starts_with("Monitor: ") || answer.starts_with("Window: "),
        "{answer:?}"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn element_queries_never_return_a_password_fields_text() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/consent"));
    let window = shell.window("test-consent-password");
    expect(window.id("plain")).to_have_text("visible");
    let secret = window.id("secret").value();
    assert!(!secret.contains("hunter2"), "{secret:?}");
    assert_eq!(secret, "\u{2022}".repeat(7));
}

/// Alt is held across the whole switch: the switcher takes the keyboard while Alt is down, and sway
/// leaves and enters its surface as window focus changes behind it, which must not read as Alt
/// going up (the modifier fixes in `wayland/src/keys.rs`).
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_switcher_focuses_the_window_chosen_while_alt_is_held() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let switcher = shell.window("atria-switcher");
    switcher.wait_until_listed();
    let _next = session.bind("Alt+Tab", "nop atria call switcher-next");
    // each one mapped and focused before the next opens: clients mapping together could reach sway
    // in either order
    let focused = |title: &str| {
        eventually("the window to be focused", || {
            session.focused_window().as_deref() == Some(title)
        });
    };
    let _one = session.open_window("switch one");
    focused("switch one");
    let _two = session.open_window("switch two");
    focused("switch two");
    let _three = session.open_window("switch three");
    focused("switch three");
    let selected = |title: &str| {
        switcher
            .role("button")
            .with_label(title)
            .element()
            .description
    };

    // most recent first: the first Tab selects "two"
    shell.keyboard().press("Alt_L");
    shell.keyboard().key("Tab");
    expect(&switcher).to_be_shown();
    eventually("the second window to be selected", || {
        selected("switch two") == "selected"
    });
    // a window maps while the switcher is open: sway takes the keyboard from the switcher's surface
    // and gives it back in one batch, with Alt held throughout
    let _four = session.open_window("switch four");
    expect(switcher.role("button").with_label("switch four")).to_be_visible();
    // the list is now four, three, two, one with "three" selected
    shell.keyboard().key("Tab");
    eventually("the next window to be selected", || {
        selected("switch two") == "selected"
    });
    expect(&switcher).to_be_shown();

    shell.keyboard().release("Alt_L");
    expect(&switcher).to_be_hidden();
    eventually("the window chosen to be focused", || {
        session.focused_window().as_deref() == Some("switch two")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_switcher_goes_back_with_shift_tab_and_escape_closes_it_keeping_the_focus() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let switcher = shell.window("atria-switcher");
    switcher.wait_until_listed();
    let _next = session.bind("Alt+Tab", "nop atria call switcher-next");
    let _previous = session.bind("Alt+Shift+Tab", "nop atria call switcher-prev");
    let focused = |title: &str| {
        eventually("the window to be focused", || {
            session.focused_window().as_deref() == Some(title)
        });
    };
    let _a = session.open_window("a window");
    focused("a window");
    let _b = session.open_window("b window");
    focused("b window");
    let _c = session.open_window("c window");
    focused("c window");
    let selected = |title: &str| {
        switcher
            .role("button")
            .with_label(title)
            .element()
            .description
            == "selected"
    };

    // most recent first: c, b, a, so Tab, Tab selects a and Shift+Tab goes back to b
    let keyboard = shell.keyboard();
    keyboard.press("Alt_L");
    keyboard.key("Tab");
    expect(&switcher).to_be_shown();
    eventually("the second window to be selected", || selected("b window"));
    keyboard.key("Tab");
    eventually("the third window to be selected", || selected("a window"));
    keyboard.press("Shift_L");
    keyboard.key("Tab");
    keyboard.release("Shift_L");
    eventually("Shift+Tab to go back", || selected("b window"));
    keyboard.release("Alt_L");
    expect(&switcher).to_be_hidden();
    eventually("the chosen window to be focused", || {
        session.focused_window().as_deref() == Some("b window")
    });

    // Escape closes it and keeps the focus where it was: the order is b, c, a now
    keyboard.press("Alt_L");
    keyboard.key("Tab");
    eventually("the second window to be selected", || selected("c window"));
    // sway gives the switcher the keyboard a moment after it maps, and an earlier Escape goes to
    // the window that has it
    eventually("Escape to close the switcher", || {
        keyboard.key("Escape");
        switcher.stats().is_some_and(|stats| !stats.shown)
    });
    keyboard.release("Alt_L");
    // sway returns the focus to the window once the closed layer surface has let go of the keyboard
    eventually("the focus to stay with the chosen window", || {
        session.focused_window().as_deref() == Some("b window")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn alt_grave_cycles_the_windows_of_the_focused_application_only() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let switcher = shell.window("atria-switcher");
    switcher.wait_until_listed();
    let _grave = session.bind("Alt+grave", "nop atria call switcher-window-next");
    let focused = |title: &str| {
        eventually("the window to be focused", || {
            session.focused_window().as_deref() == Some(title)
        });
    };
    let _one = session.open_window_as("e2e-grave-x", "x one");
    focused("x one");
    let _other = session.open_window_as("e2e-grave-y", "y window");
    focused("y window");
    let _two = session.open_window_as("e2e-grave-x", "x two");
    focused("x two");

    let keyboard = shell.keyboard();
    keyboard.press("Alt_L");
    keyboard.key("grave");
    expect(&switcher).to_be_shown();
    expect(switcher.role("button").with_label("y window")).to_have_count(0);
    expect(switcher.role("button").with_label("x two")).to_have_count(1);
    eventually("the other window of the application to be selected", || {
        switcher
            .role("button")
            .with_label("x one")
            .element()
            .description
            == "selected"
    });
    keyboard.release("Alt_L");
    expect(&switcher).to_be_hidden();
    eventually("the other window to be focused", || {
        session.focused_window().as_deref() == Some("x one")
    });
}

/// Alt is up before sway gives the switcher the keyboard, as when Alt+Tab is tapped: nobody sees
/// the release, so the switcher closes on the modifiers it finds when it gets the keyboard.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_switcher_closes_at_once_when_alt_is_released_before_it_has_the_keyboard() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let switcher = shell.window("atria-switcher");
    switcher.wait_until_listed();
    let _next = session.bind("Alt+Tab", "nop atria call switcher-next");
    let _one = session.open_window("tap one");
    eventually("the window to be focused", || {
        session.focused_window().as_deref() == Some("tap one")
    });
    let _two = session.open_window("tap two");
    eventually("the window to be focused", || {
        session.focused_window().as_deref() == Some("tap two")
    });

    let keyboard = shell.keyboard();
    keyboard.press("Alt_L");
    keyboard.key("Tab");
    keyboard.release("Alt_L");
    // the focus moves only when the switcher commits; it is hidden from the start
    eventually("the window chosen to be focused", || {
        session.focused_window().as_deref() == Some("tap one")
    });
    expect(&switcher).to_be_hidden();
}

/// `notify-send` with its answer in `answer`; it waits while there are actions or `-w`.
fn notify(args: &[&str], answer: &Path) -> std::process::Child {
    Command::new("notify-send")
        .args(args)
        .stdout(fs::File::create(answer).expect("answer file"))
        .spawn()
        .expect("notify-send")
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_notifications_action_reaches_its_sender_and_do_not_disturb_holds_banners_back() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let banners = shell.window("atria-notifications");
    let centre = shell.window("atria-notification-centre");
    banners.wait_until_listed();
    // notify-send fails while nobody owns the bus name, which the service takes after its window is listed
    shell.wait_until_available("Notifications");
    let answers = shell.dir().join("notify-answer");

    // a banner with an action; the centre replaces the banners and keeps the action
    let mut sender = notify(
        &["-t", "0", "-A", "ok=OK", "e2e action", "has a button"],
        &answers,
    );
    expect(&banners).to_be_shown();
    expect(banners.role("button").with_label("OK")).to_be_visible();
    shell.call("notifications", &[]);
    expect(&centre).to_be_shown();
    expect(&banners).to_be_hidden();
    assert!(sender.try_wait().expect("waiting").is_none(), "answered");
    centre.role("button").with_label("OK").click();
    eventually("notify-send to exit", || {
        sender.try_wait().ok().flatten().is_some()
    });
    assert_eq!(fs::read_to_string(&answers).expect("answer").trim(), "ok");

    // a click on a card dismisses it
    let mut waiting = notify(&["-t", "0", "-w", "e2e dismissed", "gone"], &answers);
    let card = centre.role("button").with_label("e2e dismissed");
    expect(card.clone()).to_be_visible();
    card.click();
    expect(card).to_have_count(0);
    eventually("notify-send to hear the close", || {
        waiting.try_wait().ok().flatten().is_some()
    });

    // do-not-disturb: a normal notification arrives without a banner, a critical one pops up
    centre
        .role("button")
        .with_label("do not disturb: off")
        .click();
    expect(centre.role("button").with_label("do not disturb: on")).to_be_visible();
    shell.call("notifications", &[]);
    expect(&centre).to_be_hidden();
    // neither waits for an action, so both have exited when they have sent
    for args in [
        &["-t", "0", "e2e quiet", "held back"][..],
        &["-t", "0", "-u", "critical", "e2e loud", "pops up"][..],
    ] {
        assert!(notify(args, &answers).wait().expect("waiting").success());
    }
    expect(&banners).to_be_shown();
    expect(banners.role("button").with_label("e2e loud")).to_be_visible();
    expect(banners.role("button").with_label("e2e quiet")).to_have_count(0);
    // the quiet one is in the history
    shell.call("notifications", &[]);
    expect(centre.role("button").with_label("e2e quiet")).to_be_visible();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_notification_centre_lists_a_notification_and_clear_empties_it() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let banners = shell.window("atria-notifications");
    let centre = shell.window("atria-notification-centre");
    banners.wait_until_listed();
    // notify-send fails while nobody owns the bus name, which the service takes after its window is listed
    shell.wait_until_available("Notifications");
    let answers = shell.dir().join("notify-answer");
    assert!(
        notify(&["-t", "0", "e2e hello", "from notify-send"], &answers)
            .wait()
            .expect("waiting")
            .success(),
        "notify-send"
    );

    shell.call("notifications", &[]);
    expect(&centre).to_be_shown();
    expect(centre.role("button").with_label("e2e hello")).to_have_count(1);
    centre.role("button").with_label("clear").click();
    expect(centre.role("button").with_label("e2e hello")).to_have_count(0);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_click_on_a_banner_focuses_the_senders_window_and_dismisses_it() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let banners = shell.window("atria-notifications");
    banners.wait_until_listed();
    shell.wait_until_available("Notifications");
    let answers = shell.dir().join("notify-answer");
    let focused = |title: &str| {
        eventually("the window to be focused", || {
            session.focused_window().as_deref() == Some(title)
        });
    };
    let _mail = session.open_window_as("e2e-banner-mail", "mail");
    focused("mail");
    let _other = session.open_window_as("e2e-banner-other", "other");
    focused("other");

    let mut sender = notify(
        &[
            "-t",
            "0",
            "-a",
            "e2e-banner-mail",
            "-h",
            "string:desktop-entry:e2e-banner-mail",
            "e2e new mail",
            "from Anna",
        ],
        &answers,
    );
    expect(banners.role("button").with_label("e2e new mail")).to_be_visible();
    banners.role("button").with_label("e2e new mail").click();
    focused("mail");
    expect(&banners).to_be_hidden();
    eventually("notify-send to exit", || {
        sender.try_wait().ok().flatten().is_some()
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_panel_volume_slider_moves_the_null_sink() {
    let session = Session::require();
    session.set_sink_volume(1.0);
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    shell.opens(&panel, || shell.call("panel", &["audio"]));
    eventually("the null sink at full volume", || {
        (session.sink_volume() - 1.0).abs() < 0.01
    });

    // half way along the slider: the cubic volume the sink reports back
    panel.id("audio/volume").click_at(0.5, 0.5);
    eventually("the sink's volume to follow the slider", || {
        (session.sink_volume() - 0.5).abs() < 0.1
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_change_from_the_panels_slider_shows_the_osd_too() {
    let session = Session::require();
    session.set_sink_volume(1.0);
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    let osd = shell.window("atria-osd");
    panel.wait_until_listed();
    shell.opens(&panel, || shell.call("panel", &["audio"]));
    expect(&osd).to_be_hidden();

    panel.id("audio/volume").click_at(0.5, 0.5);
    expect(&osd).to_be_shown();
    eventually("the OSD to show the slider's volume", || {
        osd.id("osd-level")
            .text()
            .trim_end_matches('%')
            .parse::<i32>()
            .is_ok_and(|level| level < 80)
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_panels_power_tab_sets_the_profile_the_daemon_reports() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    shell.opens(&panel, || shell.call("panel", &["power"]));
    let active = || {
        session.system_property(
            "org.freedesktop.UPower.PowerProfiles",
            "/org/freedesktop/UPower/PowerProfiles",
            "org.freedesktop.UPower.PowerProfiles",
            "ActiveProfile",
        )
    };
    let selected = |profile: &str| {
        panel
            .id(&format!("power/profile/{profile}"))
            .element()
            .description
            == "selected"
    };

    // the daemon's own profile first, then one the panel sets
    eventually("the daemon's profile to be selected", || {
        selected("balanced")
    });
    panel.id("power/profile/power-saver").click();
    eventually("the daemon to hear power-saver", || {
        active() == "power-saver"
    });
    eventually("the panel to show it", || selected("power-saver"));
    panel.id("power/profile/balanced").click();
    eventually("the daemon to hear balanced", || active() == "balanced");
    eventually("the panel to show it", || selected("balanced"));
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_privacy_indicator_shows_a_dot_for_each_capture_in_use_and_drops_it_with_the_last() {
    let session = Session::require();
    let streams = session.streams();
    let shell = Shell::start(SHELL, repo("examples/features/privacy"));
    let bar = shell.window("test-privacy");
    expect(bar.id("summary")).to_have_text("nothing captures");
    for kind in ["microphone", "camera", "screen"] {
        expect(bar.id(kind)).to_have_count(0);
    }

    // the null source recorded, as a session manager would link it
    let recorder = streams.stream(
        Direction::Record,
        "privacy-e2e-recorder",
        "application.name=Recorder",
    );
    streams.link(
        "atria-null-source:capture_MONO",
        "privacy-e2e-recorder:input_MONO",
    );
    expect(bar.id("microphone")).to_be_visible();
    expect(bar.id("summary")).to_have_text("1 in use");
    expect(bar.id("camera")).to_have_count(0);

    // a camera and a shared screen, each received by an application
    let video = [
        streams.stream(
            Direction::Playback,
            "privacy-e2e-camera",
            "media.class=Video/Source device.id=7",
        ),
        streams.stream(
            Direction::Playback,
            "privacy-e2e-portal",
            "media.class=Video/Source",
        ),
        streams.stream(
            Direction::Record,
            "privacy-e2e-seen",
            "media.class=Stream/Input/Video",
        ),
        streams.stream(
            Direction::Record,
            "privacy-e2e-shared",
            "media.class=Stream/Input/Video",
        ),
    ];
    streams.link(
        "privacy-e2e-camera:capture_MONO",
        "privacy-e2e-seen:input_MONO",
    );
    streams.link(
        "privacy-e2e-portal:capture_MONO",
        "privacy-e2e-shared:input_MONO",
    );
    expect(bar.id("camera")).to_be_visible();
    expect(bar.id("screen")).to_be_visible();
    expect(bar.id("summary")).to_have_text("3 in use");

    // a dot goes with the last of its kind, and the others stay
    drop(recorder);
    expect(bar.id("microphone")).to_have_count(0);
    expect(bar.id("camera")).to_be_visible();
    expect(bar.id("summary")).to_have_text("2 in use");
    drop(video);
    expect(bar.id("camera")).to_have_count(0);
    expect(bar.id("screen")).to_have_count(0);
    expect(bar.id("summary")).to_have_text("nothing captures");
}

/// Waits until the element has stayed where it is for a few looks: a list that changes under it
/// moves it while the layout settles, and a click lands where it was.
fn settled(element: &atria_e2e::Locator) {
    let mut last = (f64::NAN, 0);
    eventually("the element to stop moving", || {
        let y = element.element().y;
        last = if (y - last.0).abs() < 0.5 {
            (y, last.1 + 1)
        } else {
            (y, 0)
        };
        last.1 >= 5
    });
}

fn demand_of(shell: &Shell, global: &str) -> Vec<String> {
    shell
        .stats()
        .services
        .iter()
        .find(|service| service.global == global)
        .map(|service| service.demand.clone())
        .unwrap_or_default()
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_tab_that_reads_the_wifi_list_counts_while_shown_and_a_hide_withdraws_it() {
    const READ: &str = "access-points";
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    assert!(!demand_of(&shell, "Network").iter().any(|read| read == READ));

    // the list counts because the tab reads it
    shell.opens(&panel, || shell.call("panel", &["network"]));
    eventually("the Wi-Fi list to count for its reader", || {
        demand_of(&shell, "Network").iter().any(|read| read == READ)
    });

    // the reader goes with the tab, while the window stays shown
    shell.call("panel", &["audio"]);
    eventually("the Wi-Fi list to be dropped with its tab", || {
        !demand_of(&shell, "Network").iter().any(|read| read == READ)
    });

    shell.call("panel", &["network"]);
    eventually("the Wi-Fi list to count again", || {
        demand_of(&shell, "Network").iter().any(|read| read == READ)
    });
    shell.hide("atria-panel");
    expect(&panel).to_be_hidden();
    // the secret agent's activity stays: it only listens, while hidden too
    eventually(
        "nothing but the secret agent to count for Network after the hide",
        || demand_of(&shell, "Network") == ["activity-network-secret-agent"],
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn wifi_off_reaches_networkmanager_and_back() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    shell.opens(&panel, || shell.call("panel", &["network"]));
    let enabled = || {
        session.system_property(
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
            "WirelessEnabled",
        )
    };
    assert_eq!(enabled(), "true");
    // the switch writes the opposite of what Network last said, which is nothing until it answers
    expect(panel.id("network/wifi")).to_have_text("Wi-Fi off");
    panel.id("network/wifi").click();
    eventually("NetworkManager to hear Wi-Fi off", || enabled() == "false");
    expect(panel.id("network/wifi")).to_have_text("Wi-Fi on");
    settled(&panel.id("network/wifi"));
    panel.id("network/wifi").click();
    eventually("NetworkManager to hear Wi-Fi on", || enabled() == "true");
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_network_that_needs_a_password_asks_the_dialog_again_after_a_wrong_one_and_connects() {
    let shell = Shell::start(SHELL, repo("examples/features/network"));
    let panel = shell.window("test-network");
    let dialog = shell.window("test-network-secrets");
    panel.wait_until_listed();
    dialog.wait_until_listed();
    // joining asks NetworkManager for the secret through the agent the service registers once it is up
    shell.wait_until_available("Network");
    expect(&dialog).to_be_hidden();

    // joined without a password, NetworkManager asks the agent the dialog registered
    panel.label("show networks").with_role("button").click();
    panel.id("join Neighbour 5G").click();
    expect(&dialog).to_be_shown();
    expect(dialog.id("title")).to_have_text("Neighbour 5G");
    expect(dialog.id("reason")).to_have_text("A password is needed");
    expect(dialog.id("label")).to_have_text("Password");
    expect(&dialog).to_have_keyboard();

    // Escape cancels: NetworkManager fails the connection, and nothing asks any more
    shell.keyboard().key("Escape");
    expect(&dialog).to_be_hidden();
    eventually("the device to end disconnected", || {
        device_text(&panel).contains("wlan0: disconnected")
    });

    // the connection is saved now: joining it asks again, and a wrong password is asked again
    panel.id("join Neighbour 5G").click();
    expect(&dialog).to_be_shown();
    expect(dialog.id("reason")).to_have_text("A password is needed");
    expect(&dialog).to_have_keyboard();
    expect(dialog.id("armed")).to_have_text("ready");
    shell.keyboard().type_text("wrong");
    shell.keyboard().key("Return");
    expect(dialog.id("reason")).to_have_text("Wrong password, try again");
    // the request is new, so the dialog is disarmed for a moment and its field is empty
    expect(dialog.id("armed")).to_have_text("ready");
    shell.keyboard().type_text("battery staple");
    shell.keyboard().key("Return");
    expect(&dialog).to_be_hidden();
    eventually("the device to connect to the network", || {
        device_text(&panel).contains("wlan0: connected")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_device_shows_its_gateway_and_dns_server() {
    let shell = Shell::start(SHELL, repo("examples/features/network"));
    let panel = shell.window("test-network");
    panel.wait_until_listed();
    shell.wait_until_available("Network");

    // the fake's wlan0 is connected from the start, with the fake's gateway and name server
    eventually("the device's details to show", || {
        let text = panel.id("device-detail wlan0").text();
        text.contains("gateway 192.168.0.1") && text.contains("DNS 192.168.0.1")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_wireguard_profile_asks_the_dialog_for_its_keys_again_after_a_wrong_one_and_connects() {
    const PRIVATE_KEY: &str = "cHJpdmF0ZSBrZXkgZm9yIHRoZSBmYWtlIG9mZmljZSE=";
    const PRESHARED_KEY: &str = "cHJlc2hhcmVkIGtleSBmb3IgdGhlIGZha2Ugb2ZmaWNl";
    let shell = Shell::start(SHELL, repo("examples/features/network"));
    let panel = shell.window("test-network");
    let dialog = shell.window("test-network-secrets");
    panel.wait_until_listed();
    dialog.wait_until_listed();
    // joining asks NetworkManager for the secret through the agent the service registers once it is up
    shell.wait_until_available("Network");
    expect(&dialog).to_be_hidden();

    // the profile leaves its private key and the peer's pre-shared key to the agent
    panel.id("activate wg-office").click();
    expect(&dialog).to_be_shown();
    expect(dialog.id("title")).to_have_text("wg-office");
    expect(dialog.id("label")).to_have_text("Private key");
    expect(dialog.id("field-1")).to_be_visible();
    expect(&dialog).to_have_keyboard();
    expect(dialog.id("armed")).to_have_text("ready");

    // Return moves on from the first field and answers from the second
    shell.keyboard().type_text("wrong key");
    shell.keyboard().key("Return");
    shell.keyboard().type_text(PRESHARED_KEY);
    shell.keyboard().key("Return");
    expect(dialog.id("reason")).to_have_text("Wrong password, try again");
    expect(dialog.id("armed")).to_have_text("ready");

    shell.keyboard().type_text(PRIVATE_KEY);
    shell.keyboard().key("Return");
    shell.keyboard().type_text(PRESHARED_KEY);
    shell.keyboard().key("Return");
    expect(&dialog).to_be_hidden();
    expect(panel.id("active wg-office")).to_be_visible();
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_example_shells_dialog_asks_for_a_wifi_password() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    let dialog = shell.window("atria-network-secrets");
    panel.wait_until_listed();
    dialog.wait_until_listed();
    // joining asks NetworkManager for the secret through the agent the service registers once it is up
    shell.wait_until_available("Network");
    expect(&dialog).to_be_hidden();

    shell.opens(&panel, || shell.call("panel", &["network"]));
    panel.id("network/join/wlan0/Neighbour 5G").click();
    expect(&dialog).to_be_shown();
    expect(dialog.id("title")).to_have_text("Neighbour 5G");
    expect(dialog.id("reason")).to_have_text("A password is needed");
    expect(&dialog).to_have_keyboard();

    // Escape refuses: the connection fails and nothing asks any more
    shell.keyboard().key("Escape");
    expect(&dialog).to_be_hidden();

    // asked again for the saved profile; a wrong password is asked again with the reason
    panel.id("network/join/wlan0/Neighbour 5G").click();
    expect(&dialog).to_be_shown();
    expect(&dialog).to_have_keyboard();
    // Return answers only once the dialog is armed
    expect(dialog.id("armed")).to_have_text("ready");
    shell.keyboard().type_text("wrong");
    shell.keyboard().key("Return");
    expect(dialog.id("reason")).to_have_text("Wrong password, try again");
    expect(dialog.id("armed")).to_have_text("ready");
    shell.keyboard().type_text("battery staple");
    shell.keyboard().key("Return");
    expect(&dialog).to_be_hidden();
    expect(panel.id("network/disconnect/wlan0")).to_be_visible();
}

/// What the panel says of its Wi-Fi device.
fn device_text(panel: &atria_e2e::Window) -> String {
    panel.id("device wlan0").text()
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn play_pause_reaches_the_player() {
    const PLAYER: &str = "org.mpris.MediaPlayer2.fakeplayer";
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let panel = shell.window("atria-panel");
    panel.wait_until_listed();
    shell.opens(&panel, || shell.call("panel", &["media"]));
    let status = || {
        session.session_property(
            PLAYER,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            "PlaybackStatus",
        )
    };
    let button = panel.id(&format!("media/play-pause/{PLAYER}"));
    assert_eq!(status(), "Playing");
    expect(button.clone()).to_have_text("pause");

    button.click();
    eventually("the player to pause", || status() == "Paused");
    expect(button.clone()).to_have_text("play");
    button.click();
    eventually("the player to play again", || status() == "Playing");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_session_menu_powers_off_only_after_the_second_press() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let menu = shell.window("atria-session");
    menu.wait_until_listed();
    // a press before the Session service is up reaches no logind
    shell.wait_until_available("Session");
    let before = session.logind_actions().len();
    let power_off = menu.role("button").with_label("power off");
    let really = menu.role("button").with_label("really power off?");

    // the first press only asks; cancel closes the menu and forgets the question
    shell.opens(&menu, || shell.call("session", &[]));
    power_off.click();
    expect(really.clone()).to_be_visible();
    menu.role("button").with_label("cancel").click();
    expect(&menu).to_be_hidden();
    shell.opens(&menu, || shell.call("session", &[]));
    expect(power_off.clone()).to_be_visible();
    assert_eq!(session.logind_actions().len(), before);

    // asked again, the second press goes to logind and closes the menu
    power_off.click();
    expect(really.clone()).to_be_visible();
    assert_eq!(session.logind_actions().len(), before);
    really.click();
    expect(&menu).to_be_hidden();
    eventually("logind to hear PowerOff", || {
        session.logind_actions().len() > before
    });
    assert_eq!(session.logind_actions()[before..], ["PowerOff"]);

    // reboot takes its second press too
    shell.opens(&menu, || shell.call("session", &[]));
    menu.role("button").with_label("reboot").click();
    expect(menu.role("button").with_label("really reboot?")).to_be_visible();
    menu.role("button").with_label("really reboot?").click();
    expect(&menu).to_be_hidden();
    eventually("logind to hear Reboot", || {
        session.logind_actions().len() > before + 1
    });
    assert_eq!(session.logind_actions()[before..], ["PowerOff", "Reboot"]);
}

fn countdown_of(menu: &atria_e2e::Window) -> i32 {
    menu.id("power-countdown")
        .element()
        .value
        .parse()
        .unwrap_or(-1)
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_session_menu_counts_down_while_it_is_shown_and_cancel_and_escape_close_it() {
    let config = example_shell_with("power-countdown = 60\n");
    let shell = Shell::start(SHELL, config.path());
    let menu = shell.window("atria-session");
    menu.wait_until_listed();
    shell.wait_until_available("Session");
    expect(&menu).to_be_hidden();

    shell.opens(&menu, || shell.call("session", &[]));
    eventually("the countdown to run", || countdown_of(&menu) <= 58);
    menu.id("cancel").click();
    expect(&menu).to_be_hidden();

    // it starts afresh, and Escape cancels
    shell.opens(&menu, || shell.call("session", &[]));
    eventually("the countdown to start again", || countdown_of(&menu) >= 59);
    expect(&menu).to_have_keyboard();
    shell.keyboard().key("Escape");
    expect(&menu).to_be_hidden();
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_countdown_powers_off_at_zero_and_only_while_the_menu_is_shown() {
    let session = Session::require();
    let config = example_shell_with("power-countdown = 3\n");
    let shell = Shell::start(SHELL, config.path());
    let menu = shell.window("atria-session");
    menu.wait_until_listed();
    shell.wait_until_available("Session");
    let before = session.logind_actions().len();

    shell.opens(&menu, || shell.call("session", &[]));
    eventually("the countdown to reach zero and power off", || {
        session.logind_actions().len() > before
    });
    assert_eq!(
        session.logind_actions().get(before).map(String::as_str),
        Some("PowerOff")
    );
    expect(&menu).to_be_hidden();
    // hidden, nothing counts: it opens at 3 again
    shell.opens(&menu, || shell.call("session", &[]));
    assert!(
        countdown_of(&menu) >= 2,
        "the countdown kept running while hidden"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_tray_items_menu_opens_from_the_bar_and_a_checkbox_toggles() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let bar = shell.window("atria-bar");
    bar.wait_until_listed();
    let item = bar.role("button").with_label("Fake Chat");
    expect(item.clone()).to_be_visible();
    let entry = |label: &str| bar.role("button").with_label(label);
    // nothing of the menu exists before it opens
    expect(entry("[ ] Do not disturb")).to_have_count(0);

    // a right click opens the menu in the bar's popup, with the fake's entries and its separators
    item.click_with(Button::Right);
    expect(entry("Open Fake Chat")).to_be_visible();
    expect(entry("Status >")).to_be_visible();
    expect(entry("Quit")).to_be_visible();

    // the popup's elements can't be placed by the pointer, so the entry takes its default action;
    // an entry closes the menu, and the checkbox shows its new state when the menu opens again
    entry("[ ] Do not disturb").activate();
    expect(entry("Open Fake Chat")).to_have_count(0);
    item.click_with(Button::Right);
    expect(entry("[x] Do not disturb")).to_be_visible();
    entry("[x] Do not disturb").activate();
    item.click_with(Button::Right);
    expect(entry("[ ] Do not disturb")).to_be_visible();

    // a submenu entry opens its children and keeps the menu open
    entry("Status >").activate();
    expect(entry("[x] Online")).to_be_visible();
    expect(entry("[ ] Away")).to_be_visible();
    expect(entry("[ ] Do not disturb")).to_be_visible();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_left_click_on_an_item_that_only_offers_its_menu_opens_it() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let bar = shell.window("atria-bar");
    bar.wait_until_listed();
    let item = bar.role("button").with_label("Fake Sync");
    expect(item.clone()).to_be_visible();
    expect(bar.role("button").with_label("[ ] Pause syncing")).to_have_count(0);
    // the fake sets `ItemIsMenu`: the service asks the bar to show the menu instead of activating
    item.click();
    expect(bar.role("button").with_label("[ ] Pause syncing")).to_be_visible();
}

/// `atria msg call screencast-chooser` as the portal runs it, its answer in `answers`.
pub(crate) fn ask_the_chooser(answers: &Path) -> std::process::Child {
    Command::new(SHELL)
        .args(["msg", "call", "screencast-chooser"])
        .stdin(std::process::Stdio::null())
        .stdout(fs::File::create(answers).expect("answer file"))
        .spawn()
        .expect("starting msg call")
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_chooser_answers_the_window_tile_clicked_and_escape_answers_nothing() {
    let session = Session::require();
    if session.compositor() == atria_e2e::Compositor::Niri {
        // niri's own variant is in `niri.rs`
        return;
    }
    let shell = Shell::start(SHELL, repo("examples/features/chooser"));
    let window = shell.window("atria-chooser");
    let answers = shell.dir().join("chooser-answer");
    let _target = session.open_window("chooser target");

    // Escape declines: the call ends with nothing on its stdout
    let mut call = ask_the_chooser(&answers);
    expect(&window).to_be_shown();
    expect(window.role("button").with_label("chooser target")).to_be_visible();
    expect(window.id("armed")).to_have_text("ready");
    shell.keyboard().key("Escape");
    eventually("the call to end", || {
        call.try_wait().ok().flatten().is_some()
    });
    expect(&window).to_be_hidden();
    assert_eq!(fs::read_to_string(&answers).expect("the answer"), "");

    // a click on a window's tile answers that window's identifier, the one `Capture.windows` lists
    let mut call = ask_the_chooser(&answers);
    expect(&window).to_be_shown();
    let tile = window.role("button").with_label("chooser target");
    expect(tile.clone()).to_be_visible();
    // a click before the chooser is armed is dropped, so click until it answers; the window hides
    // before the call's process has ended, so no click once it's hidden
    eventually("the answer", || {
        if call.try_wait().ok().flatten().is_some() {
            return true;
        }
        if window.stats().is_some_and(|stats| stats.shown) {
            tile.click();
        }
        false
    });
    let answer = fs::read_to_string(&answers).expect("the answer");
    let identifier = answer.trim().strip_prefix("Window: ").expect("a window");
    assert!(
        !identifier.is_empty() && !identifier.starts_with("sway:"),
        "{answer:?}"
    );
    expect(&window).to_be_hidden();
}

/// Cytria's chooser shows while a request waits and hides with the answer: Escape declines.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn cytrias_chooser_shows_while_a_request_waits_and_escape_declines() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo("examples/cytria"));
    let window = shell.window("atria-chooser");
    let answers = shell.dir().join("chooser-answer");
    let mut call = ask_the_chooser(&answers);
    expect(&window).to_be_shown();
    shell.keyboard().key("Escape");
    eventually("the call to end", || {
        call.try_wait().ok().flatten().is_some()
    });
    expect(&window).to_be_hidden();
    assert_eq!(fs::read_to_string(&answers).expect("the answer"), "");
}

/// The width and height in pixels of the PNG at `path`, from its header.
fn png_size(path: &Path) -> (u32, u32) {
    let bytes = fs::read(path).expect("the PNG");
    let field = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().expect("a header"));
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "a PNG");
    (field(16), field(20))
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_screenshot_region_is_the_drag_times_the_scale() {
    let session = Session::require();
    let pictures = tempfile::tempdir().unwrap();
    let config = example_shell_with(&format!("directory = {:?}\n", pictures.path()));
    let shell = Shell::start(SHELL, config.path());
    let window = shell.window("atria-screenshot");
    window.wait_until_listed();
    let saved = || {
        fs::read_dir(pictures.path())
            .expect("the directory")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|extension| extension == "png"))
    };

    // the still is taken before the overlay shows; the toolbar is there once it has arrived
    shell.call("screenshot", &["save"]);
    expect(&window).to_be_shown();
    expect(window.role("button").with_label("Region")).to_be_visible();
    assert!(saved().is_none());

    // a drag of 240 by 130 logical pixels, clear of the toolbar
    let pointer = shell.pointer();
    pointer.move_to(300, 300);
    pointer.press(Button::Left);
    pointer.move_to(420, 380);
    pointer.move_to(540, 430);
    pointer.release(Button::Left);
    eventually("the picture to be saved", || saved().is_some());
    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few hundred"
    )]
    let expected = |logical: f64| (logical * scale).round() as u32;
    let picture = saved().expect("the saved picture");
    assert_eq!(png_size(&picture), (expected(240.0), expected(130.0)));
}

/// Cytria's region selection: a side, then a corner grabbed 15 px off, move the selection's edges
/// and a click inside keeps it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn cytrias_region_selection_is_adjusted_by_its_handles() {
    let session = Session::require();
    let pictures = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    copy_tree(&repo("examples/cytria"), config.path());
    let settings = config.path().join("settings.toml");
    let text = fs::read_to_string(&settings).unwrap();
    assert!(text.contains("screenshot-dir = \"\""));
    fs::write(
        &settings,
        text.replace(
            "screenshot-dir = \"\"",
            &format!("screenshot-dir = {:?}", pictures.path()),
        ),
    )
    .unwrap();
    let shell = Shell::start(SHELL, config.path());
    let window = shell.window("atria-screenshot");
    window.wait_until_listed();
    let pointer = shell.pointer();
    let drag = |from: (i32, i32), to: (i32, i32)| {
        pointer.move_to(from.0, from.1);
        pointer.press(Button::Left);
        pointer.move_to(i32::midpoint(from.0, to.0), i32::midpoint(from.1, to.1));
        pointer.move_to(to.0, to.1);
        pointer.release(Button::Left);
    };
    // the overlay takes pointer input a moment after it shows
    let draw_until_adjustable = || {
        eventually("a drawn region to offer its handles", || {
            drag((400, 300), (1200, 800));
            window.label("drag a handle to adjust").count() == 1
        });
    };
    let open = || {
        shell.call("screenshot", &["tools"]);
        expect(&window).to_be_shown();
        expect(window.role("button").with_label("Capture")).to_be_visible();
    };

    open();
    draw_until_adjustable();
    // the right side's middle, then the top side's, which has moved to the middle of 400 to 1400
    drag((1200, 550), (1400, 550));
    drag((900, 300), (900, 200));
    // the bottom-left corner, grabbed 15 px off
    drag((385, 815), (300, 900));
    shell.keyboard().key("Return");
    eventually("the picture to be saved", || {
        fs::read_dir(pictures.path()).unwrap().any(|entry| {
            entry.is_ok_and(|entry| entry.path().extension().is_some_and(|e| e == "png"))
        })
    });
    let picture = fs::read_dir(pictures.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|extension| extension == "png"))
        .expect("the saved picture");
    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few thousand"
    )]
    let expected = |logical: f64| (logical * scale).round() as u32;
    assert_eq!(png_size(&picture), (expected(1100.0), expected(700.0)));

    open();
    draw_until_adjustable();
    pointer.move_to(800, 550);
    pointer.press(Button::Left);
    pointer.release(Button::Left);
    expect(window.label("drag a handle to adjust")).to_be_visible();
}

/// Cytria's drawing: a stroke shows over the desktop; a freeze takes the picture without the stroke
/// (undo shows the picture bare), and unfreezing drops the picture.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn cytrias_drawing_freezes_the_screen_without_the_stroke() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo("examples/cytria"));
    let window = shell.window("atria-drawing");
    window.wait_until_listed();
    assert_eq!(
        shell.call("drawing", &["is-active"]).as_deref(),
        Some("false")
    );
    shell.call("drawing", &["activate"]);
    expect(&window).to_be_shown();
    assert_eq!(
        shell.call("drawing", &["is-active"]).as_deref(),
        Some("true")
    );

    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few thousand"
    )]
    let to_pixel = |logical: i32| (f64::from(logical) * scale).round() as u32;
    let pixel = || session.pixel(&output, to_pixel(800), to_pixel(500) + 1);
    let on_stroke = || pixel() == [0xe8, 0x40, 0x46];
    let bare = pixel();
    assert_ne!(bare, [0xe8, 0x40, 0x46]);

    let pointer = shell.pointer();
    pointer.move_to(700, 500);
    expect(&window).to_have_keyboard();
    pointer.press(Button::Left);
    pointer.sweep(&[(700, 500), (900, 500)], 4);
    pointer.release(Button::Left);
    eventually("the stroke to be drawn", on_stroke);
    let drawn = shell.footprint().rss_kib;

    // the picture is asked for after a frame without the stroke, and the stroke returns over it
    shell.keyboard().key("space");
    expect(window.label("Frozen screen")).to_be_visible();
    eventually("the stroke to be shown over the picture", on_stroke);
    let frozen = shell.footprint().rss_kib;

    // the stroke is not in the picture: without it the picture shows the screen as it was
    shell.keyboard().chord("Ctrl+z");
    eventually("the picture to show no stroke", || pixel() == bare);
    shell.keyboard().chord("Ctrl+Shift+z");
    eventually("the stroke to return", on_stroke);

    shell.keyboard().key("space");
    expect(window.label("Frozen screen")).to_be_absent();
    // measured, not asserted: the allocator decides when the freed pages go back
    eprintln!(
        "cytria drawing, resident KiB: drawn {drawn}, frozen {frozen}, unfrozen {}",
        shell.footprint().rss_kib
    );

    // the picker's text tool, a click and typing: the caret shows and the keys go to the text
    pointer.move_to(500, 700);
    pointer.press(Button::Right);
    pointer.move_to(570, 630);
    pointer.release(Button::Right);
    pointer.move_to(300, 300);
    pointer.press(Button::Left);
    pointer.release(Button::Left);
    eventually("the text to be edited", || {
        shell.call("drawing", &["is-text-editing"]).as_deref() == Some("true")
    });
    expect(window.id("caret")).to_be_visible();
    shell.keyboard().type_text("hi");
    shell.keyboard().key("Escape");
    eventually("the text to be done", || {
        shell.call("drawing", &["is-text-editing"]).as_deref() == Some("false")
    });

    // the stroke stays on the desktop after drawing ends
    shell.keyboard().key("Escape");
    eventually("drawing to end", || {
        shell.call("drawing", &["is-active"]).as_deref() == Some("false")
    });
    assert!(on_stroke());
}

/// The full examples, each a whole shell; a new one adds a line.
const FULL_EXAMPLES: [&str; 3] = ["examples/cytria", "examples/gnotria", "examples/noctria"];

/// What the headless session lacks, which a shell that uses it says once: the lock's PAM stack and
/// a settings portal.
const SESSION_LIMITS: [&str; 4] = [
    "imports Lock, but nothing can authenticate the user",
    "no way to authenticate the user",
    "no polkit agent helper",
    "org.freedesktop.portal.Desktop was not provided",
];

/// What a shell logged at `warn` or `error` level, one line each, but for [`SESSION_LIMITS`].
fn problem_lines(shell: &Shell) -> Vec<String> {
    fs::read_to_string(shell.dir().join("shell.log"))
        .unwrap()
        .lines()
        .filter(|line| line.contains(" ERROR ") || line.contains(" WARN "))
        .filter(|line| !SESSION_LIMITS.iter().any(|limit| line.contains(limit)))
        .map(str::to_owned)
        .collect()
}

#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_full_examples_start_with_fakes_show_every_window_and_log_no_error() {
    let _session = Session::require();
    for example in FULL_EXAMPLES {
        let shell = Shell::start(SHELL, repo(example));
        eventually(&format!("{example} to list its windows"), || {
            !shell.stats().windows.is_empty()
        });
        let hidden: BTreeSet<String> = shell
            .stats()
            .windows
            .into_iter()
            .filter(|window| window.starts_hidden && window.role == atria_ipc::SurfaceRole::Layer)
            .map(|window| window.namespace)
            .collect();
        assert!(!hidden.is_empty(), "{example} declares no hidden window");
        for namespace in &hidden {
            let instances = || {
                shell
                    .stats()
                    .windows
                    .into_iter()
                    .filter(|window| window.namespace == *namespace)
                    .collect::<Vec<_>>()
            };
            shell.show(namespace);
            eventually(&format!("{example}: {namespace} to draw a frame"), || {
                let windows = instances();
                windows.iter().any(|window| window.shown)
                    && windows
                        .iter()
                        .filter(|window| window.shown)
                        .all(|window| window.frames.drawn > 0)
            });
            shell.hide(namespace);
            eventually(&format!("{example}: {namespace} to hide"), || {
                instances().iter().all(|window| !window.shown)
            });
        }
        let problems = problem_lines(&shell);
        assert!(
            problems.is_empty(),
            "{example} logged:\n{}",
            problems.join("\n")
        );
    }
}

#[path = "e2e/attempts.rs"]
mod attempts;

#[path = "e2e/blur.rs"]
mod blur;

#[path = "e2e/capture.rs"]
mod capture;

#[path = "e2e/exec.rs"]
mod exec;

#[path = "e2e/faults.rs"]
mod faults;

#[path = "e2e/inhibit_idle.rs"]
mod inhibit_idle;

#[path = "e2e/input_region.rs"]
mod input_region;

#[path = "e2e/frames.rs"]
mod frames;

#[path = "e2e/greeter.rs"]
mod greeter;

#[path = "e2e/helper_stats.rs"]
mod helper_stats;

#[path = "e2e/hold.rs"]
mod hold;

#[path = "e2e/hyprland.rs"]
mod hyprland;

#[path = "e2e/lifecycle.rs"]
mod lifecycle;

#[path = "e2e/lazy_programs.rs"]
mod lazy_programs;

#[path = "e2e/niri.rs"]
mod niri;

#[path = "e2e/outputs.rs"]
mod outputs;

#[path = "e2e/overview.rs"]
mod overview;

#[path = "e2e/pictures.rs"]
mod pictures;

#[path = "e2e/protocols_compositor.rs"]
mod protocols_compositor;

#[path = "e2e/raster.rs"]
mod raster;

#[path = "e2e/rates.rs"]
mod rates;

#[path = "e2e/report.rs"]
mod report;

#[path = "e2e/reveal.rs"]
mod reveal;

#[path = "e2e/restart.rs"]
mod restart;

#[path = "e2e/scripts.rs"]
mod scripts;

#[path = "e2e/startup_errors.rs"]
mod startup_errors;

#[path = "e2e/teardown.rs"]
mod teardown;

#[path = "e2e/tree.rs"]
mod tree;

#[path = "e2e/wallpaper.rs"]
mod wallpaper;

// Group 5 of the test audit: reloads, bursts of show and hide, and a shell without its fakes.

/// A copy of a config directory the test may edit.
fn copied_config(from: &str) -> tempfile::TempDir {
    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let config = tempfile::tempdir().unwrap();
    copy(&repo(from), config.path());
    config
}

const RELOAD: &str = "crates/runtime/atria/tests/e2e/reload";

/// Replaces `from` with `to` in the copy's `shell.slint`, which it must contain once.
fn edit_shell_slint(config: &Path, from: &str, to: &str) {
    let path = config.join("shell.slint");
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches(from).count(), 1, "{from} in shell.slint");
    fs::write(&path, text.replace(from, to)).unwrap();
}

fn loads(shell: &Shell) -> u32 {
    shell.stats().config.loads
}

/// A config that fails to compile on a reload leaves everything running and says where the error
/// is; the repaired file loads.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_broken_reload_keeps_the_running_windows_and_reports_where() {
    let config = copied_config(RELOAD);
    let shell = Shell::start(SHELL, config.path());
    let bar = shell.window("test-reload-bar");
    expect(bar.id("version")).to_have_text("one");
    let loaded = loads(&shell);

    // a text that names a property nobody declared: an error at the line of the text
    let line = fs::read_to_string(config.path().join("shell.slint"))
        .unwrap()
        .lines()
        .position(|line| line.contains(r#"text: "one";"#))
        .unwrap()
        + 1;
    edit_shell_slint(config.path(), r#"text: "one";"#, "text: no-such-property;");
    let refused = shell.reload().unwrap_err();
    eprintln!("e2e reload refused: {refused}");
    assert!(
        refused.contains(&format!("shell.slint:{line}:")),
        "the refusal names the file and line {line}: {refused}"
    );
    assert!(refused.contains("no-such-property"), "{refused}");

    // nothing was dropped: the windows are there, shown, and answer
    expect(&bar).to_be_shown();
    expect(bar.id("version")).to_have_text("one");
    shell.call("bump", &[]);
    expect(bar.id("count")).to_have_text("count 1");
    assert_eq!(loads(&shell), loaded, "a failed load is not a load");

    edit_shell_slint(config.path(), "text: no-such-property;", r#"text: "two";"#);
    shell.reload().unwrap();
    expect(&bar).to_be_shown();
    expect(bar.id("version")).to_have_text("two");
    assert_eq!(loads(&shell), loaded + 1);
}

const SHELL_RELOAD: &str = "crates/runtime/atria/tests/e2e/shell-reload";

/// A reload the config asks for from a callback happens, once.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_callback_that_calls_shell_reload_reloads_the_config() {
    let shell = Shell::start(SHELL, repo(SHELL_RELOAD));
    expect(&shell.window("test-shell-reload")).to_be_shown();
    let loaded = loads(&shell);

    shell.call("reload-now", &[]);
    eventually("the reload to load", || loads(&shell) == loaded + 1);
    expect(&shell.window("test-shell-reload")).to_be_shown();
}

/// A window that reloads when it is created reloads once: the call from the new window, made
/// while the reload settles, is dropped with a warning.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_reloads_when_created_reloads_once_and_logs_the_loop() {
    let config = copied_config(SHELL_RELOAD);
    edit_shell_slint(
        config.path(),
        "reload-on-init: false;",
        "reload-on-init: true;",
    );
    let shell = Shell::start(SHELL, config.path());
    expect(&shell.window("test-shell-reload")).to_be_shown();
    eventually("the window's reload to load", || loads(&shell) == 2);
    wait(Duration::from_millis(2500));
    assert_eq!(loads(&shell), 2, "the reloads looped");
    let log = fs::read_to_string(shell.dir().join("shell.log")).unwrap_or_default();
    assert_eq!(log.matches("Shell.reload() dropped").count(), 1, "{log}");
}

/// `State` outlives a reload, a call a window deferred ends with an error when the reload takes the
/// window, and what a reload does to the windows that start hidden: all of them start as they do
/// at startup, so a shown one is hidden again unless its `shown-while` still holds.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn state_survives_a_reload_and_a_deferred_call_ends_with_an_error() {
    let shell = Shell::start(SHELL, repo(RELOAD));
    let bar = shell.window("test-reload-bar");
    let panel = shell.window("test-reload-panel");
    let kept = shell.window("test-reload-kept");
    shell.call("bump", &[]);
    shell.call("bump", &[]);
    expect(bar.id("count")).to_have_text("count 2");
    shell.show("test-reload-panel");
    expect(&panel).to_be_shown();
    shell.call("keep", &["true"]);
    expect(&kept).to_be_shown();

    let mut waiting = Command::new(SHELL)
        .args(["msg", "call", "--timeout", "30", "ask"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("atria msg call");
    eventually("the deferred call to wait", || {
        bar.id("waiting").text() != "waiting 0"
    });
    assert!(
        waiting.try_wait().unwrap().is_none(),
        "the call waits for its answer"
    );

    shell.reload().unwrap();

    let ended = Instant::now();
    let status = loop {
        if let Some(status) = waiting.try_wait().unwrap() {
            break status;
        }
        assert!(
            ended.elapsed() < Duration::from_secs(5),
            "the call is still waiting 5 s after the reload took its window"
        );
        wait(Duration::from_millis(20));
    };
    let mut said = String::new();
    std::io::Read::read_to_string(&mut waiting.stderr.take().unwrap(), &mut said).unwrap();
    eprintln!("e2e deferred call after a reload: {status}: {said}");
    assert!(!status.success(), "the call fails");
    assert!(said.contains("went away"), "{said}");

    // the shared state is the same in the new windows
    expect(&bar).to_be_shown();
    expect(bar.id("count")).to_have_text("count 2");
    // the window that was shown on request starts hidden, as at startup; the one that follows a
    // condition that still holds is shown
    expect(&panel).to_be_hidden();
    expect(&kept).to_be_shown();
    // the new bar has no call waiting
    expect(bar.id("waiting")).to_have_text("waiting 0");
}

/// A reload drops the old config's windows after the trim of its compile; what they held goes back
/// to the kernel a moment later instead of staying in the heap: about 30 MB of the example shell's.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_gives_what_the_old_windows_held_back_to_the_kernel() {
    const KEPT: u64 = 10 << 20;
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    // the second half of the first load, and the trim after its windows were made
    shell.window("atria-panel").wait_until_listed();
    wait(Duration::from_secs(2));
    let anon = || shell.stats().process.memory.rss_anon;
    let before = anon();
    shell.reload().unwrap();
    eventually("the old windows' memory to go back to the kernel", || {
        anon() < before + KEPT
    });
}

const BURSTS: &str = "crates/runtime/atria/tests/e2e/bursts";

fn frames(window: &atria_e2e::Window) -> u64 {
    window.stats().map_or(0, |stats| stats.frames.drawn)
}

/// Show, hide and show again before the compositor answers any of them, from a handler and as
/// three requests in a row: the window ends shown, with a frame drawn after the last show, and for
/// a lingering window the hide in between is taken back without a remap.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn show_hide_show_in_one_burst_ends_shown_and_drawn() {
    let shell = Shell::start(SHELL, repo(BURSTS));
    for namespace in ["test-burst-plain", "test-burst-linger"] {
        let window = shell.window(namespace);
        window.wait_until_listed();
        let drawn = shell.opens(&window, || {
            shell.call("show-hide-show", &[namespace]);
        });
        eprintln!("e2e burst {namespace}: drawn {drawn:?} after a show-hide-show in one turn");
        expect(&window).to_be_shown();
        // longer than the linger: a hide that took effect would have unmapped it by now
        wait(Duration::from_millis(700));
        expect(&window).to_be_shown();
        let drawn = frames(&window);
        assert!(drawn > 0, "{namespace} drew nothing");

        // the same as three requests, the way a client sends them
        shell.hide(namespace);
        shell.show(namespace);
        shell.hide(namespace);
        shell.show(namespace);
        wait(Duration::from_millis(700));
        expect(&window).to_be_shown();
        assert!(
            window
                .stats()
                .is_some_and(|stats| stats.shown_frame_ns.is_some()),
            "{namespace} has no frame since the last show"
        );
        // and it still hides
        shell.hide(namespace);
        expect(&window).to_be_hidden();
    }
}

/// Fifty toggles from outside, one after the other: the windows end as the last one left them, the
/// shell has no thread or window more than before, and the next show draws.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn fifty_toggles_end_hidden_with_consistent_stats() {
    let shell = Shell::start(SHELL, repo(BURSTS));
    let before = shell.stats();
    for namespace in ["test-burst-plain", "test-burst-linger"] {
        let window = shell.window(namespace);
        window.wait_until_listed();
        for toggle in 1..=50 {
            if toggle % 2 == 1 {
                shell.show(namespace);
            } else {
                shell.hide(namespace);
            }
        }
        eventually("the linger of the last hide to end", || {
            window.stats().is_some_and(|stats| !stats.shown)
        });
        let stats = window.stats().unwrap();
        assert!(!stats.shown, "{namespace} is still shown");
        assert_eq!(stats.shown_frame_ns, None, "{namespace}");
        assert!(
            stats.demand.is_empty(),
            "{namespace} wants {:?}",
            stats.demand
        );
    }
    let after = shell.stats();
    assert_eq!(after.windows.len(), before.windows.len());
    assert_eq!(after.process.threads, before.process.threads);
    assert_eq!(after.config.loads, before.config.loads);

    let window = shell.window("test-burst-plain");
    shell.opens(&window, || shell.show("test-burst-plain"));
    expect(&window).to_be_shown();
}

/// A hide that follows its show in the same turn comes before the compositor's first configure: the
/// window never draws, not then and not when the configure of the surface it asked for arrives.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_hide_before_the_first_frame_commits_nothing_later() {
    let shell = Shell::start(SHELL, repo(BURSTS));
    for namespace in ["test-burst-plain", "test-burst-linger"] {
        let window = shell.window(namespace);
        window.wait_until_listed();
        shell.call("hide-at-once", &[namespace]);
        // a configure takes a few milliseconds; a frame after it would show in this time
        wait(Duration::from_millis(1500));
        let stats = window.stats().unwrap();
        assert!(!stats.shown, "{namespace} is shown");
        assert_eq!(stats.frames.drawn, 0, "{namespace} drew a frame");
        assert_eq!(stats.first_frame_ms, None, "{namespace}");
        assert_eq!(stats.shown_frame_ns, None, "{namespace}");
    }
    // and showing it afterwards works
    let window = shell.window("test-burst-plain");
    shell.opens(&window, || shell.show("test-burst-plain"));
    expect(&window).to_be_shown();
}

/// What a shell logged at `error` level, one line each.
fn error_lines(shell: &Shell) -> Vec<String> {
    fs::read_to_string(shell.dir().join("shell.log"))
        .unwrap()
        .lines()
        .filter(|line| line.contains(" ERROR "))
        .map(str::to_owned)
        .collect()
}

/// The services that need the fakes' D-Bus names are unavailable, not failing, while those are
/// missing, and the shell finds them when they start.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn the_example_shell_without_fakes_logs_no_error_and_recovers_when_they_start() {
    const FAKED: [&str; 4] = ["Network", "Session", "Power", "Bluetooth"];
    let available = |shell: &Shell| -> Vec<bool> {
        let services = shell.stats().services;
        FAKED
            .iter()
            .map(|name| {
                services
                    .iter()
                    .any(|service| service.global == *name && service.available == Some(true))
            })
            .collect()
    };
    let session = Session::require();
    let mut fakes = session.without_fakes();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    expect(&shell.window("atria-bar")).to_be_shown();
    wait(Duration::from_secs(4));
    assert_eq!(
        available(&shell),
        [false; 4],
        "{FAKED:?} without their daemons"
    );
    // the lock's PAM service doesn't exist in a test session; the log says so once, as an error
    let errors: Vec<_> = error_lines(&shell)
        .into_iter()
        .filter(|line| !line.contains("imports Lock, but nothing can authenticate the user"))
        .collect();
    assert!(errors.is_empty(), "errors without the fakes: {errors:#?}");

    fakes.start();
    eventually("the services to find the fakes", || {
        available(&shell) == [true; 4]
    });
    expect(&shell.window("atria-bar")).to_be_shown();
}

/// A test that stops the fakes leaves the session as it found it: running if they ran, and not if
/// they did not, so the next test of the session sees the same fakes.
#[test]
#[ignore = "end-to-end: runs in a headless session with the fakes (docs/testing.md)"]
fn a_test_without_fakes_leaves_the_fakes_as_it_found_them() {
    let session = Session::require();
    assert!(session.fakes_run(), "the fakes run when the test begins");
    let outer = session.without_fakes();
    assert!(!session.fakes_run());
    // the session has none, so a guard that finds none puts none back
    drop(session.without_fakes());
    assert!(
        !session.fakes_run(),
        "the fakes came back that were not there"
    );
    drop(outer);
    assert!(session.fakes_run(), "the fakes are back");
}

const NORMAL_WINDOW: &str = "examples/features/normal-window";
const NORMAL_TESTS: &str = "crates/runtime/atria/tests/e2e/normal-window";

/// The 500 ms of `Armed` and a margin: a click on the confirming button before it is ignored.
fn wait_until_armed(dialog: &atria_e2e::Window) {
    expect(dialog.id("dialog-armed")).to_have_text("ready");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_floating_dialog_is_centred_with_its_app_id_and_title_and_a_tiled_window_fills_the_workspace() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_WINDOW));
    let dialog = shell.window("test-normal-dialog");
    let settings = shell.window("test-normal-settings");
    expect(&dialog).to_be_hidden();
    expect(&settings).to_be_hidden();
    assert!(session.sway_window("test-normal-dialog").is_none());

    shell.show("test-normal-dialog");
    shell.show("test-normal-settings");
    expect(&dialog).to_be_shown();
    expect(&settings).to_be_shown();
    eventually("sway to list both windows", || {
        session.sway_window("test-normal-dialog").is_some()
            && session.sway_window("test-normal-settings").is_some()
    });

    let floating = session
        .sway_window("test-normal-dialog")
        .expect("the dialog");
    let tiled = session
        .sway_window("test-normal-settings")
        .expect("the tiled window");
    let (ox, oy, width, height) = session.output_rect();
    assert_eq!(floating.title, "Confirm");
    assert!(
        floating.floating,
        "a floating window's size hints float it: {floating:?}"
    );
    assert!(
        (floating.x + floating.width / 2 - (ox + width / 2)).abs() <= 1
            && (floating.y + floating.height / 2 - (oy + height / 2)).abs() <= 1,
        "the dialog is centred on the {width}x{height} output: {floating:?}"
    );
    assert_eq!(tiled.title, "Settings");
    assert!(!tiled.floating, "no size hints, so it tiles: {tiled:?}");
    assert!(
        tiled.width >= width - 8 && tiled.height >= height - 60,
        "the tiled window fills the workspace the compositor gives it: {tiled:?}"
    );

    // the shell's own stats say what the config calls them
    let stats = dialog.stats().expect("the dialog's stats");
    assert_eq!(stats.title.as_deref(), Some("Confirm"));
    assert_eq!(
        stats.placement, None,
        "a normal window has no layer placement"
    );
    let list = Command::new(SHELL)
        .args(["msg", "list"])
        .output()
        .expect("atria msg list");
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    assert!(
        list.contains("test-normal-dialog") && list.contains("\"Confirm\""),
        "msg list names the window by app id and title:\n{list}"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_list_leaves_out_the_shells_own_dialog_and_keeps_another_clients_window() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_WINDOW));
    let bar = shell.window("test-normal-bar");
    let _client = session.open_window("kit client");
    shell.show("test-normal-dialog");
    expect(&shell.window("test-normal-dialog")).to_be_shown();

    // `Compositor.windows` has both, and marks only the shell's own
    expect(bar.id("mark-Confirm")).to_have_text("own");
    expect(bar.id("mark-kit client")).to_have_text("other");
    // the window list filters on it
    expect(bar.id("listed-kit client")).to_have_text("kit client");
    expect(bar.id("listed-Confirm")).to_have_count(0);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_dialog_takes_typed_text_and_a_click_on_its_button_once_it_is_armed() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_WINDOW));
    let dialog = shell.window("test-normal-dialog");
    shell.show("test-normal-dialog");
    expect(dialog.id("dialog-status")).to_have_text("waiting");
    wait_until_armed(&dialog);
    eventually("sway to focus the dialog", || {
        session
            .sway_window("test-normal-dialog")
            .is_some_and(|window| window.focused)
    });

    shell.keyboard().type_text("report.txt");
    expect(dialog.id("dialog-field")).to_have_text("report.txt");
    // the click goes where sway's tree puts the window: a normal window has no layer placement
    dialog.role("button").with_label("Replace").click();
    expect(dialog.id("dialog-status")).to_have_text("confirmed: report.txt");

    dialog.role("button").with_label("Cancel").click();
    expect(&dialog).to_be_hidden();
    eventually("sway to drop the window", || {
        session.sway_window("test-normal-dialog").is_none()
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_bar_button_shows_the_dialog_and_the_tiled_window_toggles() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_WINDOW));
    let bar = shell.window("test-normal-bar");
    bar.role("button").with_label("show the dialog").click();
    expect(&shell.window("test-normal-dialog")).to_be_shown();
    eventually("the dialog in sway's tree", || {
        session.sway_window("test-normal-dialog").is_some()
    });

    bar.role("button")
        .with_label("toggle the tiled window")
        .click();
    expect(&shell.window("test-normal-settings")).to_be_shown();
    bar.role("button")
        .with_label("toggle the tiled window")
        .click();
    expect(&shell.window("test-normal-settings")).to_be_hidden();
    eventually("the tiled window gone from sway's tree", || {
        session.sway_window("test-normal-settings").is_none()
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn closing_from_the_compositor_hides_a_window_and_a_handler_can_keep_it() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_WINDOW));
    let dialog = shell.window("test-normal-dialog");
    let settings = shell.window("test-normal-settings");

    // no handler: closing hides it, and it opens again
    shell.show("test-normal-dialog");
    eventually("the dialog in sway's tree", || {
        session.sway_window("test-normal-dialog").is_some()
    });
    session.swaymsg(&["[app_id=test-normal-dialog]", "kill"]);
    expect(&dialog).to_be_hidden();
    eventually("the dialog gone from sway's tree", || {
        session.sway_window("test-normal-dialog").is_none()
    });
    shell.show("test-normal-dialog");
    expect(&dialog).to_be_shown();
    eventually("the dialog back in sway's tree", || {
        session.sway_window("test-normal-dialog").is_some()
    });

    // a handler that keeps the window while it holds text, and asks once
    shell.show("test-normal-settings");
    eventually("the tiled window focused", || {
        session
            .sway_window("test-normal-settings")
            .is_some_and(|window| window.focused)
    });
    shell.keyboard().type_text("draft");
    expect(settings.id("settings-notes")).to_have_text("draft");
    session.swaymsg(&["[app_id=test-normal-settings]", "kill"]);
    expect(settings.id("settings-status")).to_have_text("unsaved text: close again to discard");
    expect(&settings).to_be_shown();
    assert!(
        session.sway_window("test-normal-settings").is_some(),
        "the handler kept the window"
    );
    session.swaymsg(&["[app_id=test-normal-settings]", "kill"]);
    expect(&settings).to_be_hidden();
    eventually("the tiled window gone from sway's tree", || {
        session.sway_window("test-normal-settings").is_none()
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn show_and_hide_by_namespace_reach_normal_windows_and_one_closed_while_always_shown_opens_again() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_TESTS));
    let always = shell.window("test-normal-always");
    expect(&always).to_be_shown();
    eventually("the window in sway's tree", || {
        session.sway_window("test-normal-always").is_some()
    });

    shell.hide("test-normal-always");
    expect(&always).to_be_hidden();
    eventually("the window gone", || {
        session.sway_window("test-normal-always").is_none()
    });
    shell.show("test-normal-always");
    expect(&always).to_be_shown();
    eventually("the window back", || {
        session.sway_window("test-normal-always").is_some()
    });

    // closed by the user: hidden, whatever `starts-hidden` says, and `show` opens it again
    session.swaymsg(&["[app_id=test-normal-always]", "kill"]);
    expect(&always).to_be_hidden();
    shell.show("test-normal-always");
    expect(&always).to_be_shown();
    eventually("the window back after the close", || {
        session.sway_window("test-normal-always").is_some()
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_normal_window_lingers_after_a_hide_and_hides_itself_after_its_countdown() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_TESTS));
    let lingers = shell.window("test-normal-linger");
    let expires = shell.window("test-normal-expires");

    shell.show("test-normal-linger");
    eventually("the window in sway's tree", || {
        session.sway_window("test-normal-linger").is_some()
    });
    shell.hide("test-normal-linger");
    // 1500 ms of linger: asked to hide, still mapped
    wait(Duration::from_millis(500));
    assert!(
        session.sway_window("test-normal-linger").is_some(),
        "the window stays mapped while it lingers"
    );
    assert!(lingering(&shell, "test-normal-linger"));
    eventually("the window gone after the linger", || {
        session.sway_window("test-normal-linger").is_none()
    });
    expect(&lingers).to_be_hidden();

    shell.show("test-normal-expires");
    eventually("the window in sway's tree", || {
        session.sway_window("test-normal-expires").is_some()
    });
    wait(Duration::from_millis(400));
    expect(&expires).to_be_shown();
    eventually("the window gone after hide-after", || {
        session.sway_window("test-normal-expires").is_none()
    });
    expect(&expires).to_be_hidden();
}

const LIFECYCLE: &str = "crates/runtime/atria/tests/e2e/lifecycle";

/// `shown` runs once for a show and `hidden` once after the unmap; a show during the linger is
/// neither, and a hide and a show after the unmap are `H` then `S`.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn shown_and_hidden_follow_the_mapping_of_the_window() {
    let shell = Shell::start(SHELL, repo(LIFECYCLE));
    let window = shell.window("test-lifecycle");
    let log = window.id("log");
    expect(&window).to_be_hidden();

    shell.opens(&window, || shell.show("test-lifecycle"));
    expect(log.clone()).to_have_text("S");

    // the linger plays: hidden waits for the unmap
    shell.hide("test-lifecycle");
    assert!(lingering(&shell, "test-lifecycle"), "the linger plays");
    expect(log.clone()).to_have_text("S");
    expect(&window).to_be_hidden();
    shell.opens(&window, || shell.show("test-lifecycle"));
    expect(log.clone()).to_have_text("SHS");

    // a show during the linger turns the fade around: no event
    shell.hide("test-lifecycle");
    assert!(lingering(&shell, "test-lifecycle"), "the linger plays");
    shell.show("test-lifecycle");
    wait(Duration::from_millis(500));
    expect(log.clone()).to_have_text("SHS");

    // a hide and a show right after the unmap, a few times: strictly alternating
    for _ in 0..3 {
        shell.hide("test-lifecycle");
        expect(&window).to_be_hidden();
        shell.opens(&window, || shell.show("test-lifecycle"));
    }
    expect(log).to_have_text("SHSHSHSHS");
}

/// A hide of any kind fails the call the window deferred: `hidden` runs for `atria msg hide` too.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn hiding_a_window_by_ipc_ends_the_call_it_deferred() {
    let shell = Shell::start(SHELL, repo(LIFECYCLE));
    let window = shell.window("test-lifecycle");
    shell.opens(&window, || shell.show("test-lifecycle"));
    let mut waiting = Command::new(SHELL)
        .args(["msg", "call", "--timeout", "30", "pick"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("atria msg call");
    wait(Duration::from_millis(300));
    assert!(waiting.try_wait().unwrap().is_none(), "the call waits");
    let hidden_at = Instant::now();
    shell.hide("test-lifecycle");
    let status = loop {
        if let Some(status) = waiting.try_wait().unwrap() {
            break status;
        }
        assert!(
            hidden_at.elapsed() < Duration::from_secs(5),
            "the call still waits after the window is hidden"
        );
        wait(Duration::from_millis(10));
    };
    eprintln!(
        "e2e deferred call ended {:?} after the hide: {status}",
        hidden_at.elapsed()
    );
    assert!(!status.success());
    let mut said = String::new();
    std::io::Read::read_to_string(&mut waiting.stderr.take().unwrap(), &mut said).unwrap();
    assert!(said.contains("cancelled"), "{said}");
}

/// An Escape nothing accepts hides the window; one an element accepts, a popup that closes with it,
/// stays with that element.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_escape_no_element_accepts_hides_the_window() {
    let shell = Shell::start(SHELL, repo(LIFECYCLE));
    let window = shell.window("test-lifecycle");
    let field = window.id("field");

    // a text field passes Escape on: nothing accepts it
    shell.opens(&window, || shell.show("test-lifecycle"));
    shell.keyboard().type_text("abc");
    expect(field.clone()).to_have_text("abc");
    shell.keyboard().key("Escape");
    expect(&window).to_be_hidden();

    // an element that accepts it keeps the window
    shell.opens(&window, || shell.show("test-lifecycle"));
    shell.call("set-guard", &["true"]);
    shell.keyboard().key("Escape");
    expect(window.id("kept")).to_have_text("kept 1");
    wait(Duration::from_millis(500));
    expect(&window).to_be_shown();
    shell.call("set-guard", &["false"]);
    shell.keyboard().key("Escape");
    expect(&window).to_be_hidden();

    // a popup takes its own Escape, and the next one is the window's
    shell.opens(&window, || shell.show("test-lifecycle"));
    window.id("open").click();
    expect(window.id("menu")).to_be_visible();
    shell.keyboard().key("Escape");
    expect(window.id("menu")).to_have_count(0);
    wait(Duration::from_millis(500));
    expect(&window).to_be_shown();
    shell.keyboard().key("Escape");
    expect(&window).to_be_hidden();
}

/// A `NormalWindow` with `escape-hides` hides on an Escape the compositor delivers to it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_escape_hides_a_normal_window_that_asks_for_it() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(NORMAL_TESTS));
    let window = shell.window("test-normal-escape");
    shell.show("test-normal-escape");
    expect(&window).to_be_shown();
    eventually("sway to focus the window", || {
        session
            .sway_window("test-normal-escape")
            .is_some_and(|window| window.focused)
    });
    shell.keyboard().key("Escape");
    expect(&window).to_be_hidden();
    eventually("sway to drop the window", || {
        session.sway_window("test-normal-escape").is_none()
    });
}

/// `Clipboard.set-text` works while no window wants the clipboard: the service opens what it needs
/// for the write and serves the text until another client copies.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_copy_needs_no_read_of_the_clipboard() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/copy"));
    for text in ["first", "second"] {
        let started = Instant::now();
        shell.call("copy", &[text]);
        eventually(&format!("`{text}` to be pasted"), || {
            shell.clipboard() == text
        });
        eprintln!("e2e copy of `{text}` pasted after {:?}", started.elapsed());
    }
    wait(Duration::from_secs(2));
    assert_eq!(
        shell.clipboard(),
        "second",
        "served until another client copies"
    );
}

const LIBRARY: &str = "crates/runtime/atria/tests/e2e/library";

/// A show's argument is `Surface.argument` before `shown` runs, changes in place for a window that is
/// shown, and is empty after a show without one.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_show_hands_the_window_its_argument() {
    let shell = Shell::start(SHELL, repo(LIBRARY));
    let window = shell.window("test-argument");
    shell.opens(&window, || shell.show_with("test-argument", "one"));
    expect(window.id("argument")).to_have_text("one");
    expect(window.id("seen")).to_have_text("one;");

    shell.show_with("test-argument", "two");
    expect(window.id("argument")).to_have_text("two");
    expect(window.id("seen")).to_have_text("one;");

    shell.hide("test-argument");
    expect(&window).to_be_hidden();
    shell.opens(&window, || shell.show("test-argument"));
    expect(window.id("argument")).to_have_text("");
    expect(window.id("seen")).to_have_text("one;;");
}

/// Showing a window of a group hides the group's other shown windows.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn showing_a_window_of_a_group_hides_the_others() {
    let shell = Shell::start(SHELL, repo(LIBRARY));
    let first = shell.window("test-group-a");
    let second = shell.window("test-group-b");
    shell.opens(&first, || shell.show("test-group-a"));
    expect(&first).to_be_shown();
    shell.opens(&second, || shell.show("test-group-b"));
    expect(&second).to_be_shown();
    expect(&first).to_be_hidden();
    shell.opens(&first, || shell.show("test-group-a"));
    expect(&second).to_be_hidden();
}

/// A `SecretField` is cleared after it was sent, after a pause without an edit and when its window hides.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_secret_field_clears_itself() {
    let shell = Shell::start(SHELL, repo(LIBRARY));
    let window = shell.window("test-secret");
    let field = window.id("field");
    shell.opens(&window, || shell.show("test-secret"));

    shell.keyboard().type_text("hunter2");
    expect(field.clone()).to_have_text("hunter2");
    shell.keyboard().key("Return");
    expect(window.id("sent")).to_have_text("sent 7");
    // at once, not after the pause that clears it too
    assert_eq!(field.text(), "", "cleared by the send");

    shell.keyboard().type_text("abc");
    expect(field.clone()).to_have_text("abc");
    expect(field.clone()).to_have_text("");

    shell.keyboard().type_text("xyz");
    expect(field.clone()).to_have_text("xyz");
    shell.hide("test-secret");
    expect(&window).to_be_hidden();
    shell.opens(&window, || shell.show("test-secret"));
    assert_eq!(field.text(), "", "cleared by the hide, not by the pause");
}

/// A `SecretField` that had the focus when it was disabled has it again when it is enabled, so a
/// key typed then lands in it; the fixture takes the focus away while it is disabled.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_secret_field_takes_the_focus_back_when_it_is_enabled_again() {
    let shell = Shell::start(SHELL, repo(LIBRARY));
    let window = shell.window("test-secret");
    let field = window.id("field");
    shell.opens(&window, || shell.show("test-secret"));

    shell.keyboard().type_text("a");
    expect(field.clone()).to_have_text("a");

    shell.call("set-editable", &["false"]);
    expect(window.id("focus")).to_have_text("unfocused");
    shell.call("set-editable", &["true"]);
    expect(window.id("focus")).to_have_text("focused");
    shell.keyboard().type_text("c");
    expect(field).to_have_text("ac");
}

/// A `Logic` answers IPC calls without ever being a window.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn logic_answers_calls_and_is_no_window_to_show() {
    let shell = Shell::start(SHELL, repo(LIBRARY));
    assert_eq!(shell.call("logic-ping", &[]).as_deref(), Some("pong"));
    let stats = shell.stats();
    assert!(
        stats
            .windows
            .iter()
            .filter(|window| window.namespace == "atria-logic")
            .all(|window| !window.shown),
        "the logic is never mapped"
    );
}

const TOUCH_TYPING: &str = "crates/runtime/atria/tests/e2e/touch-typing";

/// A tap on a text field of the shell turns `Keyboard.touch-typing` on, with the field's kind.
/// The finger is put into the shell's touch path over IPC, since the headless compositor has no
/// touch device; the compositor still sees the exclusive keyboard the tap asks for.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_tap_on_a_text_field_turns_touch_typing_on_with_its_kind() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(TOUCH_TYPING));
    let window = shell.window("test-touch-typing");
    shell.show("test-touch-typing");
    expect(&window).to_be_shown();
    expect(window.id("state")).to_have_text("hardware");

    window.id("text-field").tap();
    expect(window.id("state")).to_have_text("touch text");
    expect(&window).to_have_keyboard();

    window.id("number-field").tap();
    expect(window.id("state")).to_have_text("touch number");

    window.id("secret-field").tap();
    expect(window.id("state")).to_have_text("touch password");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_key_from_the_keyboard_or_a_pointer_button_turns_touch_typing_off() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(TOUCH_TYPING));
    let window = shell.window("test-touch-typing");
    shell.show("test-touch-typing");
    expect(&window).to_be_shown();

    window.id("text-field").tap();
    expect(window.id("state")).to_have_text("touch text");
    expect(&window).to_have_keyboard();
    shell.keyboard().key("b");
    expect(window.id("text-field")).to_have_text("b");
    expect(window.id("state")).to_have_text("hardware");

    window.id("text-field").tap();
    expect(window.id("state")).to_have_text("touch text");
    window.id("number-field").click();
    expect(window.id("state")).to_have_text("hardware");
}

/// The keys the shell sends itself are the on-screen keyboard's, and must not end what its taps
/// began; the text arrives, so the keys did reach the field.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn keys_the_shell_sends_itself_leave_touch_typing_on() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(TOUCH_TYPING));
    let window = shell.window("test-touch-typing");
    shell.show("test-touch-typing");
    expect(&window).to_be_shown();

    window.id("text-field").tap();
    expect(window.id("state")).to_have_text("touch text");
    expect(&window).to_have_keyboard();
    shell.call("type-a", &[]);
    expect(window.id("text-field")).to_have_text("a");
    shell.call("hold-a", &[]);
    shell.call("release-a", &[]);
    expect(window.id("text-field")).to_have_text("aa");
    expect(window.id("state")).to_have_text("touch text");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn touch_typing_ends_with_the_window() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(TOUCH_TYPING));
    let window = shell.window("test-touch-typing");
    shell.show("test-touch-typing");
    expect(&window).to_be_shown();

    window.id("text-field").tap();
    expect(window.id("state")).to_have_text("touch text");
    shell.hide("test-touch-typing");
    expect(&window).to_be_hidden();
    shell.show("test-touch-typing");
    expect(window.id("state")).to_have_text("hardware");
}

const KEYBOARD: &str = "crates/runtime/atria/tests/e2e/keyboard";
const KEYBOARD_LAYOUTS: &str = "crates/runtime/atria/tests/e2e/keyboard-layouts";

/// The example shell's launcher is a field of the shell: a tap on it shows the on-screen keyboard,
/// whose keys type into it with `Keyboard.send`, and a key from the hardware keyboard hides it again. The
/// hide key can't end touch typing, so the window waits for that to end.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_tap_on_the_launchers_field_shows_the_keyboard_and_its_keys_type_into_it() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let launcher = shell.window("atria-launcher");
    let keyboard = shell.window("keyboard");
    shell.show("atria-launcher");
    expect(&launcher).to_be_shown();
    expect(&keyboard).to_be_hidden();

    launcher.label("command").tap();
    expect(&keyboard).to_be_shown();
    expect(&launcher).to_have_keyboard();
    keyboard.id("key-h").tap();
    keyboard.id("key-i").tap();
    expect(launcher.label("command")).to_have_text("hi");
    keyboard.id("key-backspace").tap();
    expect(launcher.label("command")).to_have_text("h");

    // Shift is for one character
    keyboard.id("key-shift").tap();
    keyboard.id("key-a").tap();
    expect(launcher.label("command")).to_have_text("hA");
    keyboard.id("key-a").tap();
    expect(launcher.label("command")).to_have_text("hAa");
    keyboard.id("key-page").tap();
    keyboard.id("key-1").tap();
    expect(launcher.label("command")).to_have_text("hAa1");
    keyboard.id("key-space").tap();
    expect(launcher.label("command")).to_have_text("hAa1 ");
    expect(&keyboard).to_be_shown();

    // the hardware keyboard ends it
    shell.keyboard().key("b");
    expect(launcher.label("command")).to_have_text("hAa1 b");
    expect(&keyboard).to_be_hidden();
}

/// The example greeter shows the keyboard of its `keys.slint` (a copy of the test shell's, beside its
/// files) under its form when the password field is touched, and its keys type into the field with
/// `Keyboard.send`. Nothing is submitted. Run it in a session whose fakes play `scenarios/greeter.toml`, which
/// the greeter's greetd needs; the kit's tap needs one greeter window, so one output.
#[test]
#[ignore = "end-to-end: runs in a headless session with the greeter's fakes (docs/testing.md)"]
fn a_tap_on_the_greeters_password_field_shows_the_keyboard_that_types_into_it() {
    let session = Session::require();
    assert_eq!(
        session.outputs().len(),
        1,
        "the kit taps one greeter window"
    );
    let shell = Shell::start(SHELL, repo("examples/greeter"));
    let greeter = shell.window("atria-greeter");
    expect(&greeter).to_be_shown();
    expect(greeter.id("key-h")).to_have_count(0);

    let field = greeter.label("password");
    field.tap();
    expect(greeter.id("key-h")).to_have_count(1);
    expect(greeter.id("key-hide")).to_have_count(0);
    greeter.id("key-h").tap();
    greeter.id("key-i").tap();
    eventually("the taps to type", || field.value().chars().count() == 2);
    greeter.id("key-backspace").tap();
    eventually("Backspace to delete", || field.value().chars().count() == 1);

    // the hardware keyboard ends touch typing, and the keys go
    shell.keyboard().key("b");
    expect(greeter.id("key-h")).to_have_count(0);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_tap_on_the_field_shows_the_keyboard_again_after_its_hide_key() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let launcher = shell.window("atria-launcher");
    let keyboard = shell.window("keyboard");
    shell.show("atria-launcher");
    expect(&launcher).to_be_shown();
    launcher.label("command").tap();
    expect(&keyboard).to_be_shown();
    expect(&launcher).to_have_keyboard();

    keyboard.id("key-hide").tap();
    expect(&keyboard).to_be_hidden();
    launcher.label("command").tap();
    expect(&keyboard).to_be_shown();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_number_field_shows_the_number_pad() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(KEYBOARD));
    let fields = shell.window("test-keyboard-fields");
    let keyboard = shell.window("keyboard");
    expect(&fields).to_be_shown();
    expect(&keyboard).to_be_hidden();

    fields.id("text-field").tap();
    expect(&keyboard).to_be_shown();
    expect(keyboard.id("key-q")).to_have_count(1);
    expect(keyboard.id("key-sign")).to_have_count(0);

    fields.id("number-field").tap();
    expect(keyboard.id("key-q")).to_have_count(0);
    expect(keyboard.id("key-sign")).to_have_count(1);
    expect(&fields).to_have_keyboard();
    keyboard.id("key-7").tap();
    keyboard.id("key-0").tap();
    expect(fields.id("number-field")).to_have_text("70");
    keyboard.id("key-backspace").tap();
    expect(fields.id("number-field")).to_have_text("7");
}

/// The letters follow the layout: `z` is on the top row in German and `y` on it otherwise, and
/// the example's own follows the compositor's, which is `us` in the headless session.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_keyboard_picks_its_letters_by_layout() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(KEYBOARD_LAYOUTS));
    let rows = |namespace: &str| {
        let window = shell.window(namespace);
        expect(&window).to_be_shown();
        (
            window.id("key-y").element().y,
            window.id("key-z").element().y,
        )
    };
    let (y, z) = rows("test-keyboard-us");
    assert!(y < z, "us has y above z: {y} {z}");
    let (y, z) = rows("test-keyboard-de");
    assert!(z < y, "de has z above y: {y} {z}");
    let (y, z) = rows("test-keyboard-session");
    assert!(y < z, "the session's layout is us: {y} {z}");
}

/// A shell that may type into other clients, with the keyboard of the example opened by hand.
fn typing_keyboard_shell() -> Shell {
    Shell::builder(SHELL, repo(KEYBOARD))
        .env("ATRIA_INPUT_METHOD", "always")
        .start()
}

/// Opened by hand, with a field of another client active, a tap on a letter commits it and Backspace
/// arrives as a key; a long press opens the accents and lifting on one commits it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn opened_by_hand_the_keyboard_types_into_another_clients_field() {
    let session = Session::require();
    // a tap uses no device, and the seat has no keyboard for the virtual one's keys until one exists
    session.keyboard().key("Shift_L");
    let shell = typing_keyboard_shell();
    let fields = shell.window("test-keyboard-fields");
    let keyboard = shell.window("keyboard");
    expect(&fields).to_be_shown();
    let client = session.open_text_field("typing target", field("normal", false));
    expect(fields.id("active")).to_have_text("active");
    shell.call("toggle-keyboard", &[]);
    expect(&keyboard).to_be_shown();

    keyboard.id("key-a").tap();
    eventually("the letter to arrive", || client.written() == ["commit:a"]);
    keyboard.id("key-backspace").tap();
    eventually("Backspace to arrive", || client.keys() == ["BackSpace"]);

    // a long press with the real pointer: it is no touch, so it doesn't end anything
    keyboard.id("key-a").hover();
    shell.pointer().press(Button::Left);
    eventually("the accents to open", || {
        keyboard.id("accent-ä").count() == 1
    });
    keyboard.id("accent-ä").hover();
    shell.pointer().release(Button::Left);
    eventually("the accent to arrive", || {
        client.written() == ["commit:a", "commit:ä"]
    });

    shell.call("toggle-keyboard", &[]);
    expect(&keyboard).to_be_hidden();
}

/// Where no field of another client is active, the keyboard opened by hand sends every key,
/// letters included, which a client without text input (a terminal) takes.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn opened_by_hand_the_keyboard_sends_keys_to_a_client_without_text_input() {
    let session = Session::require();
    // a tap uses no device, and the seat has no keyboard for the virtual one's keys until one exists
    session.keyboard().key("Shift_L");
    let shell = typing_keyboard_shell();
    let fields = shell.window("test-keyboard-fields");
    let keyboard = shell.window("keyboard");
    expect(&fields).to_be_shown();
    let client = session.open_window("no text input");
    expect(fields.id("active")).to_have_text("idle");
    shell.call("toggle-keyboard", &[]);
    expect(&keyboard).to_be_shown();
    keyboard.id("key-a").tap();
    eventually("the letter to arrive", || client.keys() == ["a"]);
}

/// A rounded clip that grows from width 0 draws all of its children once it has grown. The clip
/// renders them into a layer, which was sized for the first frame's width and kept.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_rounded_clip_that_grows_from_nothing_draws_its_second_child() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/clip-grow"));
    let window = shell.window("test-clip-grow");
    expect(&shell.window("test-clip-grow-control")).to_be_shown();
    expect(&window).to_be_hidden();

    shell.call("set-flag", &["true"]);
    expect(&window).to_be_shown();

    // the tab is 94 wide when grown, 10 from the output's right edge, 40 from its top; the red
    // square is 8 + 12 + 6 into it and 6 below its top
    let (_, _, width, _) = session.output_rect_of(&output);
    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few thousand"
    )]
    let to_pixel = |logical: i32| (f64::from(logical) * scale).round() as u32;
    let (x, y) = (
        to_pixel(width - 10 - 94 + 8 + 12 + 6 + 30),
        to_pixel(40 + 6),
    );
    eventually("the second child to be drawn in the grown tab", || {
        session.pixel(&output, x, y) == [0xff, 0x00, 0x00]
    });
}

const CLIPBOARD: &str = "crates/runtime/atria/tests/e2e/clipboard";
const TEXT: &str = "text/plain;charset=utf-8";
const SECRET_HINT: &str = "x-kde-passwordManagerHint";

/// Puts `text` on the session's clipboard the way an application does: `wl-copy` keeps serving it
/// from a process of its own.
fn copy_text(text: &str) {
    let status = Command::new("wl-copy")
        .arg(text)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("running wl-copy");
    assert!(status.success(), "wl-copy failed");
}

/// Ctrl+V pastes the clipboard into the field the keyboard is in.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn ctrl_v_pastes_the_clipboard_into_a_text_field() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(CLIPBOARD));
    let window = shell.window("test-clipboard");
    copy_text("hello");
    window.id("plain").click();
    eventually("the paste to arrive", || {
        shell.keyboard().chord("Ctrl+v");
        window.id("plain").text().contains("hello")
    });
    // one paste put it there once
    assert_eq!(window.id("plain").text(), "hello");
}

/// A password field and the library's `SecretField` take a paste, which is what a passphrase from
/// a password manager into pinentry needs.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn ctrl_v_pastes_into_a_password_field_and_a_secret_field() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(CLIPBOARD));
    let window = shell.window("test-clipboard");
    copy_text("correct-horse");
    window.id("password").click();
    eventually("the password field to hold the paste", || {
        shell.keyboard().chord("Ctrl+v");
        window.id("password-text").text() == "correct-horse"
    });
    window.id("secret").click();
    shell.keyboard().chord("Ctrl+v");
    expect(window.id("secret-text")).to_have_text("correct-horse");
}

/// A copy a password manager marks as secret pastes when the user asks for it: the hint keeps it
/// out of the history, not out of a paste.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_copy_marked_as_secret_pastes() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(CLIPBOARD));
    let window = shell.window("test-clipboard");
    let _owner = session.own_selection(
        &[SECRET_HINT, "text/plain", TEXT],
        "from-the-manager",
        atria_e2e::Serves::Text,
    );
    window.id("secret").click();
    eventually("the secret to be pasted", || {
        shell.keyboard().chord("Ctrl+v");
        window.id("secret-text").text() == "from-the-manager"
    });
}

/// Ctrl+C copies the selection of a plain field to the clipboard; a password field and a
/// `SecretField` never do, so the clipboard keeps what it had.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn ctrl_c_copies_out_of_a_plain_field_and_never_out_of_a_password_field() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(CLIPBOARD));
    let window = shell.window("test-clipboard");
    window.id("plain").click();
    shell.keyboard().type_text("copyme");
    expect(window.id("plain")).to_have_text("copyme");
    shell.keyboard().chord("Ctrl+a");
    shell.keyboard().chord("Ctrl+c");
    eventually("the text to reach the clipboard", || {
        shell.clipboard() == "copyme"
    });

    // another client's copy, which ours must not replace from a password field
    copy_text("previous");
    eventually("the other copy to be current", || {
        shell.clipboard() == "previous"
    });
    for (field, mirror) in [("password", "password-text"), ("secret", "secret-text")] {
        window.id(field).click();
        shell.keyboard().type_text("hunter2");
        expect(window.id(mirror)).to_have_text("hunter2");
        shell.keyboard().chord("Ctrl+a");
        shell.keyboard().chord("Ctrl+c");
        shell.keyboard().chord("Ctrl+x");
        wait(Duration::from_millis(300));
        assert_eq!(shell.clipboard(), "previous", "{field} copied");
        expect(window.id(mirror)).to_have_text("hunter2");
    }
}

/// Ctrl+X copies and removes the selection of a plain field.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn ctrl_x_cuts_out_of_a_plain_field() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo(CLIPBOARD));
    let window = shell.window("test-clipboard");
    window.id("plain").click();
    shell.keyboard().type_text("cutme");
    shell.keyboard().chord("Ctrl+a");
    shell.keyboard().chord("Ctrl+x");
    eventually("the text to reach the clipboard", || {
        shell.clipboard() == "cutme"
    });
    expect(window.id("plain")).to_have_text("");
    shell.keyboard().chord("Ctrl+v");
    expect(window.id("plain")).to_have_text("cutme");
}

/// A copy that is more than a pipe holds (64 KiB) reaches a reader whole: the reader asks when the
/// pipe is empty, so the rest follows as it drains.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_copy_of_more_than_the_pipe_holds_is_whole() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(CLIPBOARD));
    let window = shell.window("test-clipboard");
    let text = "0123456789".repeat(10_000);
    let owner = session.own_selection(&[TEXT], &text, atria_e2e::Serves::Text);
    window.id("plain").click();
    eventually("the paste to arrive", || {
        shell.keyboard().chord("Ctrl+v");
        window.id("plain").text().len() == text.len()
    });
    drop(owner);
    shell.keyboard().chord("Ctrl+a");
    shell.keyboard().chord("Ctrl+c");
    eventually("the whole text to reach the clipboard", || {
        shell.clipboard().len() == text.len()
    });
    assert_eq!(shell.clipboard(), text);
}

/// A source that is asked for its text and never writes leaves the field as it was, and the UI
/// goes on after the 200 ms a paste waits at most.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_paste_from_a_source_that_never_writes_gives_up_and_the_ui_goes_on() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo(CLIPBOARD));
    let window = shell.window("test-clipboard");
    window.id("plain").click();
    shell.keyboard().type_text("ab");
    expect(window.id("plain")).to_have_text("ab");

    let owner = session.own_selection(&[TEXT], "never-written", atria_e2e::Serves::Nothing);
    shell.keyboard().chord("Ctrl+v");
    eventually("the source to be asked", || owner.asked() > 0);
    let started = Instant::now();
    shell.keyboard().type_text("c");
    expect(window.id("plain")).to_have_text("abc");
    eprintln!(
        "e2e paste from a silent source: the next key landed {:?} after it was typed",
        started.elapsed()
    );
    shell.budget(
        "the UI after a paste gave up",
        started.elapsed(),
        Duration::from_secs(2),
    );
}

// Drops into windows: another program drags text or files over the shell's windows
// (docs/guide/how-to/drag-and-drop.md). The kit's drag source starts the drags from its own
// window, which the tests put in the middle of the output, away from the windows of the config.
const DRAG_DROP: &str = "crates/runtime/atria/tests/e2e/drag-drop";
const URI_LIST: &str = "text/uri-list";

/// The shell of the drop tests, logging what the platform says about reads and drags.
fn drop_shell() -> Shell {
    Shell::builder(SHELL, repo(DRAG_DROP))
        .env("RUST_LOG", "atria_wayland=debug")
        .start()
}

/// A drag source in the middle of the output.
fn drag_source(
    session: &Session,
    types: &[&str],
    text: &str,
    serves: atria_e2e::Serves,
    actions: atria_e2e::Actions,
) -> atria_e2e::DragSource {
    let (x, y, width, height) = session.output_rect();
    session.open_drag_source(
        types,
        text,
        serves,
        actions,
        (x + width / 2, y + height / 2),
    )
}

/// Presses the left button on the source and waits for the compositor to take the drag.
fn grab(session: &Session, shell: &Shell, source: &atria_e2e::DragSource) {
    let (x, y, width, height) = session.output_rect();
    let entered = source.count("entered");
    let started = source.count("started");
    let left = source.count("left");
    shell
        .pointer()
        .move_to(x + width / 2 + 32, y + height / 2 + 32);
    eventually("the pointer to enter the source", || {
        source.count("entered") > entered
    });
    shell.pointer().press(Button::Left);
    eventually("the drag to start", || source.count("started") > started);
    // the compositor took the drag when it takes the pointer from the source's window: motion
    // before that is no drag
    eventually("the compositor to take the drag", || {
        source.count("left") > left
    });
}

/// Ends the drag where the pointer is.
fn release(shell: &Shell) {
    shell.pointer().release(Button::Left);
}

/// A drag of `text` that is dropped on `window` at `at` arrives: the window counts one more drop
/// and the source is finished. What every misuse test checks last: the shell still takes a
/// normal drag.
fn assert_a_normal_drop_works(session: &Session, shell: &Shell, window: &atria_e2e::Window) {
    let drops = |window: &atria_e2e::Window| {
        window
            .id("drops")
            .text()
            .trim_start_matches("drops ")
            .parse::<u32>()
            .unwrap_or_default()
    };
    let before = drops(window);
    let source = drag_source(
        session,
        &[TEXT],
        "normal",
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
    );
    grab(session, shell, &source);
    shell.pointer().move_to(40, 40);
    expect(window.id("state")).to_have_text("over");
    // a release before the compositor heard what was taken is no drop
    eventually("the source to hear the action", || {
        source.count("action:copy") > 0
    });
    release(shell);
    eventually("the drop to arrive", || drops(window) == before + 1);
    eventually("the source to be finished", || {
        source.count("finished") == 1
    });
    expect(window.id("state")).to_have_text("away");
}

/// What a misuse must leave as it found it: no pipe or thread, every read ended one way (started
/// is done, gave up or cancelled), and nothing worse than a `debug` line in the log.
struct Rest {
    footprint: atria_e2e::Footprint,
}

impl Rest {
    fn take(shell: &Shell) -> Self {
        Self {
            footprint: shell.footprint(),
        }
    }

    fn assert_kept(&self, shell: &Shell) {
        eventually("the pipes and threads to be as they were", || {
            let now = shell.footprint();
            now.fds <= self.footprint.fds && now.threads <= self.footprint.threads
        });
        eventually("every read to have ended", || {
            let ended = [
                "drag_in_read_done",
                "drag_in_read_cancelled",
                "drag_in_read_gave_up",
            ]
            .iter()
            .map(|name| shell.events().count(name))
            .sum::<usize>();
            ended == shell.events().count("drag_in_read_started")
        });
        let trouble: Vec<String> = shell
            .log_text()
            .lines()
            .filter(|line| line.contains(" WARN ") || line.contains(" ERROR "))
            .map(str::to_owned)
            .collect();
        assert!(trouble.is_empty(), "the shell complained: {trouble:?}");
    }
}

/// A shell with its window listed and one normal drop behind it, so the footprint is taken warm.
fn warm_drop_shell(session: &Session) -> (Shell, atria_e2e::Window) {
    let shell = drop_shell();
    let window = shell.window("test-drop");
    window.wait_until_listed();
    assert_a_normal_drop_works(session, &shell, &window);
    (shell, window)
}

fn text_source(session: &Session, text: &str) -> atria_e2e::DragSource {
    drag_source(
        session,
        &[TEXT],
        text,
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
    )
}

/// A dragged text hovers a window, which takes it with the action the source proposes first, and
/// the drop reaches it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_dragged_text_hovers_a_window_and_is_dropped_on_it() {
    let session = Session::require();
    let shell = drop_shell();
    let window = shell.window("test-drop");
    window.wait_until_listed();
    let source = drag_source(
        &session,
        &[TEXT, "text/plain"],
        "hello",
        atria_e2e::Serves::Text,
        atria_e2e::Actions::CopyOrMove,
    );
    grab(&session, &shell, &source);
    shell.pointer().move_to(50, 60);
    expect(window.id("state")).to_have_text("over");
    eventually("the source to hear what was taken", || {
        source.events().contains(&format!("target:{TEXT}"))
            && source.events().contains(&"action:move".to_owned())
    });
    expect(window.id("spot")).to_have_text("at 50,60");
    assert_eq!(source.count(&format!("send:{TEXT}")), 1);
    release(&shell);
    expect(window.id("drops")).to_have_text("drops 1");
    eventually("the source to be finished", || {
        source.count("finished") == 1
    });
    // the compositor ends a finished drag's source with `cancelled`, which follows `finished`
    let events = source.events();
    let at = |event: &str| events.iter().position(|seen| seen == event);
    assert!(at("dropped") < at("finished"), "{events:?}");
    assert!(
        at("finished") < at("cancelled").or(Some(usize::MAX)),
        "{events:?}"
    );
    expect(window.id("state")).to_have_text("away");
    assert_eq!(shell.events().count("drag_in_read_started"), 1);
    assert_eq!(shell.events().count("drag_in_read_done"), 1);
}

/// A list of files is read as paths, and a list with one bad entry is not taken as files: the
/// text of the same offer is, when it has some.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_dragged_list_of_files_is_taken_whole_or_not_at_all() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let rest = Rest::take(&shell);
    let no_files = shell.events().count_with("drag_in_payload", |fields| {
        fields.get("files").and_then(serde_json::Value::as_u64) == Some(0)
    });
    let files = "# from a file manager\r\nfile:///tmp/a%20b\r\nfile://localhost/tmp/caf%C3%A9\r\n";
    let source = drag_source(
        &session,
        &[URI_LIST],
        files,
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
    );
    grab(&session, &shell, &source);
    shell.pointer().move_to(50, 60);
    expect(window.id("state")).to_have_text("over");
    eventually("the list to be accepted", || {
        source.events().contains(&format!("target:{URI_LIST}"))
    });
    assert_eq!(
        shell.events().count_with("drag_in_payload", |fields| fields
            .get("files")
            .and_then(serde_json::Value::as_u64)
            == Some(2)),
        1
    );
    release(&shell);
    eventually("the drop to arrive", || source.count("finished") == 1);
    drop(source);

    // one entry that is no local file: no list, and the text of the offer when it has some
    let bad = "file:///tmp/a\r\nhttp://example.org/b\r\n";
    let source = drag_source(
        &session,
        &[URI_LIST, TEXT],
        bad,
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
    );
    grab(&session, &shell, &source);
    shell.pointer().move_to(60, 70);
    expect(window.id("state")).to_have_text("over");
    eventually("the text to be accepted", || {
        source.events().contains(&format!("target:{TEXT}"))
    });
    assert_eq!(
        shell.events().count_with("drag_in_payload", |fields| fields
            .get("files")
            .and_then(serde_json::Value::as_u64)
            == Some(0)),
        no_files + 1
    );
    release(&shell);
    eventually("the drop to arrive", || source.count("finished") == 1);
    drop(source);

    // and with nothing else to take, the drag is refused
    let source = drag_source(
        &session,
        &[URI_LIST],
        bad,
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
    );
    let asks = window.id("asks").text();
    grab(&session, &shell, &source);
    shell.pointer().move_to(70, 80);
    eventually("the list to be read and refused", || {
        shell.events().count_with("drag_in_payload", |fields| {
            fields.get("files").and_then(serde_json::Value::as_u64) == Some(0)
        }) == no_files + 2
    });
    expect(window.id("state")).to_have_text("away");
    expect(window.id("asks")).to_have_text(&asks);
    release(&shell);
    eventually("the source to be cancelled", || {
        source.count("cancelled") == 1
    });
    assert_eq!(source.count("finished"), 0);
    drop(source);
    rest.assert_kept(&shell);
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// Types the window doesn't take (an image, a type of no one's) and an offer with no type at all
/// start no read, reach no `DropArea`, and are refused; an offer of ten thousand types has its
/// text found.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_offer_with_no_type_the_window_takes_is_refused_without_a_read() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let rest = Rest::take(&shell);
    let started = shell.events().count("drag_in_read_started");
    let asks = window.id("asks").text();
    let many: Vec<String> = (0..10_000)
        .map(|number| format!("x-test/{number}"))
        .collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    for types in [&["image/png", "application/x-foo"][..], &[][..], &many[..]] {
        let source = drag_source(
            &session,
            types,
            "x",
            atria_e2e::Serves::Text,
            atria_e2e::Actions::Copy,
        );
        let entered = shell.events().count("drag_in_entered");
        grab(&session, &shell, &source);
        shell.pointer().move_to(50, 60);
        shell.pointer().move_to(55, 65);
        eventually("the drag to enter", || {
            shell.events().count("drag_in_entered") == entered + 1
        });
        expect(window.id("state")).to_have_text("away");
        release(&shell);
        eventually("the source to be cancelled", || {
            source.count("cancelled") == 1
        });
        assert_eq!(source.count("send:text/plain"), 0);
    }
    assert_eq!(shell.events().count("drag_in_read_started"), started);
    expect(window.id("asks")).to_have_text(&asks);

    // among ten thousand types the text type is found
    let mut types = many.clone();
    types.insert(5_000, TEXT);
    let source = drag_source(
        &session,
        &types,
        "found",
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
    );
    grab(&session, &shell, &source);
    shell.pointer().move_to(50, 60);
    expect(window.id("state")).to_have_text("over");
    release(&shell);
    eventually("the drop to arrive", || source.count("finished") == 1);
    drop(source);
    rest.assert_kept(&shell);
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// What a source can do wrong with its text: bytes that are not UTF-8, more than a megabyte, a
/// line of ten, a flood, a drip and silence. The read gives up, once for the enter, and the shell
/// answers meanwhile.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_source_that_writes_what_it_should_not_is_refused_once() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let rest = Rest::take(&shell);
    let big = "a".repeat(1_500_000);
    let line = "b".repeat(10 << 20);
    let cases: [(&str, atria_e2e::Serves, &str); 6] = [
        ("bad utf-8", atria_e2e::Serves::BadUtf8, ""),
        ("over a megabyte", atria_e2e::Serves::Text, &big),
        ("a line of ten megabytes", atria_e2e::Serves::Text, &line),
        ("a flood", atria_e2e::Serves::Endless, ""),
        ("a drip", atria_e2e::Serves::Drip, ""),
        ("silence", atria_e2e::Serves::Nothing, ""),
    ];
    for (name, serves, text) in cases {
        let source = drag_source(&session, &[TEXT], text, serves, atria_e2e::Actions::Copy);
        let gave_up = shell.events().count("drag_in_read_gave_up");
        let done = shell.events().count("drag_in_read_done");
        grab(&session, &shell, &source);
        shell.pointer().move_to(50, 60);
        // the shell answers while the read waits
        let asked = Instant::now();
        expect(window.id("state")).to_have_text("away");
        shell.budget(
            &format!("{name}: the shell answers while the read waits"),
            asked.elapsed(),
            Duration::from_millis(800),
        );
        // a bad text is read and found bad, the rest give up
        eventually(&format!("the read of {name} to end"), || {
            shell.events().count("drag_in_read_gave_up") + shell.events().count("drag_in_read_done")
                == gave_up + done + 1
        });
        // moving on over the window doesn't ask again
        for point in [(60, 70), (70, 80), (80, 90)] {
            shell.pointer().move_to(point.0, point.1);
        }
        assert_eq!(source.count(&format!("send:{TEXT}")), 1, "{name}");
        expect(window.id("state")).to_have_text("away");
        release(&shell);
        eventually("the source to be cancelled", || {
            source.count("cancelled") == 1
        });
        drop(source);
        rest.assert_kept(&shell);
    }
    assert_eq!(shell.events().count("drag_in_read_gave_up"), 5);
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// A source that hangs up while the shell reads from it ends the drag: the compositor ends it, the
/// read is cancelled, and nothing waits.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_source_that_dies_mid_drag_leaves_nothing_behind() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let rest = Rest::take(&shell);
    let source = drag_source(
        &session,
        &[TEXT],
        "x",
        atria_e2e::Serves::Dies,
        atria_e2e::Actions::Copy,
    );
    grab(&session, &shell, &source);
    shell.pointer().move_to(50, 60);
    eventually("the source to die", || source.count("died") == 1);
    eventually("the drag to be over", || {
        shell.events().count("drag_in_read_cancelled")
            + shell.events().count("drag_in_read_gave_up")
            + shell.events().count("drag_in_read_done")
            == shell.events().count("drag_in_read_started")
    });
    expect(window.id("state")).to_have_text("away");
    release(&shell);
    drop(source);
    rest.assert_kept(&shell);
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// A drag that crosses the window's edge in both directions, with the read of its text in flight
/// and with it done, never released, leaves no read behind, no pipe, no thread and no hover stuck
/// on the `DropArea`, and the source is cancelled once.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_crossing_the_window_edge_with_and_without_a_read_leaves_nothing_behind() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let source = text_source(&session, "x");
    grab(&session, &shell, &source);
    let rest = Rest::take(&shell);
    let entered = shell.events().count("drag_in_entered");
    // out again at once, with the read in flight or not yet begun
    for _ in 0..3 {
        shell.pointer().move_to(50, 60);
        shell.pointer().move_to(700, 500);
    }
    // out again only after the read ended
    for _ in 0..3 {
        let done = shell.events().count("drag_in_read_done");
        shell.pointer().move_to(50, 60);
        eventually("the read to end", || {
            shell.events().count("drag_in_read_done") > done
        });
        shell.pointer().move_to(700, 500);
    }
    // a flood of motion inside the window
    shell
        .pointer()
        .sweep(&[(10, 10), (290, 190), (10, 190), (290, 10)], 3);
    shell.pointer().move_to(700, 500);
    assert!(shell.events().count("drag_in_entered") >= entered + 6);
    expect(window.id("state")).to_have_text("away");
    release(&shell);
    eventually("the source to be cancelled", || {
        source.count("cancelled") == 1
    });
    drop(source);
    rest.assert_kept(&shell);
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// An enter while the read of the one before waits (a source that is slow to write) starts a read
/// of its own and cancels the first: reads never pile up.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_new_enter_cancels_the_read_the_one_before_waits_for() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let rest = Rest::take(&shell);
    let source = drag_source(
        &session,
        &[TEXT],
        "x",
        atria_e2e::Serves::Nothing,
        atria_e2e::Actions::Copy,
    );
    let started = shell.events().count("drag_in_read_started");
    grab(&session, &shell, &source);
    for _ in 0..5 {
        shell.pointer().move_to(50, 60);
        eventually("a read to start", || {
            shell.events().count("drag_in_read_started") > started
        });
        shell.pointer().move_to(700, 500);
    }
    eventually("the reads to be cancelled", || {
        shell.events().count("drag_in_read_cancelled") >= 5
    });
    release(&shell);
    eventually("the source to be cancelled", || {
        source.count("cancelled") == 1
    });
    drop(source);
    rest.assert_kept(&shell);
    expect(window.id("state")).to_have_text("away");
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// A drag held over a window and let go where nothing takes it, or over a window that refuses
/// every drag, or over no window at all, is cancelled, with the hover ended once.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_that_nothing_takes_ends_the_hover_and_is_cancelled() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let refuses = shell.window("test-drop-refuses");
    refuses.wait_until_listed();
    let rest = Rest::take(&shell);
    let (_, y, _, height) = session.output_rect();

    // let go over the window that refuses
    let source = text_source(&session, "x");
    grab(&session, &shell, &source);
    shell.pointer().move_to(50, y + height - 50);
    eventually("the refusing window to be asked", || {
        refuses.id("asks").text() != "asks 0"
    });
    expect(refuses.id("state")).to_have_text("away");
    release(&shell);
    eventually("the source to be cancelled", || {
        source.count("cancelled") == 1
    });
    assert_eq!(source.count("dropped"), 0);
    assert_eq!(refuses.id("drops").text(), "drops 0");

    // hover the accepting window, move off it and let go on no window
    let left = shell.events().count("drag_in_left");
    grab(&session, &shell, &source);
    shell.pointer().move_to(50, 60);
    expect(window.id("state")).to_have_text("over");
    shell.pointer().move_to(800, 400);
    expect(window.id("state")).to_have_text("away");
    let asks = window.id("asks").text();
    shell.pointer().move_to(810, 410);
    release(&shell);
    eventually("the source to be cancelled again", || {
        source.count("cancelled") == 2
    });
    assert_eq!(shell.events().count("drag_in_left"), left + 1);
    expect(window.id("asks")).to_have_text(&asks);
    drop(source);
    rest.assert_kept(&shell);
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// A drag across several windows tells each its own enter and leave, in its own logical pixels.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_across_windows_reaches_each_in_its_own_pixels() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let other = shell.window("test-drop-other");
    other.wait_until_listed();
    let (x, _, width, _) = session.output_rect();
    let source = text_source(&session, "x");
    grab(&session, &shell, &source);
    shell.pointer().move_to(30, 40);
    expect(window.id("state")).to_have_text("over");
    shell.pointer().move_to(x + width - 150, 60);
    expect(other.id("state")).to_have_text("over");
    expect(window.id("state")).to_have_text("away");
    expect(other.id("spot")).to_have_text("at 50,60");
    shell.pointer().move_to(120, 90);
    expect(window.id("state")).to_have_text("over");
    expect(other.id("state")).to_have_text("away");
    expect(window.id("spot")).to_have_text("at 120,90");
    eventually("the source to hear the action", || {
        source.count("action:copy") > 0
    });
    release(&shell);
    eventually("the drop to arrive", || source.count("finished") == 1);
    assert_eq!(other.id("drops").text(), "drops 0");
}

/// The same at the scales a laptop and its monitor have: the position is in the window's logical
/// pixels at every one.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drop_position_is_in_logical_pixels_at_every_scale() {
    struct Scaled<'a>(&'a Session, String);
    impl Drop for Scaled<'_> {
        fn drop(&mut self) {
            drop(self.0.try_swaymsg(&["output", &self.1, "scale", "1"]));
        }
    }

    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let output = session.outputs().into_iter().next().unwrap_or_default();
    let _restore = Scaled(&session, output.clone());
    for scale in ["2", "1.5"] {
        session.swaymsg(&["output", &output, "scale", scale]);
        eventually("the scale to reach the shell", || {
            (session.output_scale() - scale.parse::<f64>().unwrap_or_default()).abs() < 0.01
        });
        let source = text_source(&session, "x");
        grab(&session, &shell, &source);
        shell.pointer().move_to(60, 40);
        expect(window.id("state")).to_have_text("over");
        eventually("the position to be the logical one", || {
            window.id("spot").text() == "at 60,40"
        });
        eventually("the source to hear the action", || {
            source.count("action:copy") > 0
        });
        release(&shell);
        eventually("the drop to arrive", || source.count("finished") == 1);
    }
}

/// A window that hides while a drag hovers it takes no drop, and shows again as if nothing was.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_hides_under_a_hovering_drag_takes_no_drop() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let hides = shell.window("test-drop-hides");
    let (x, y, width, height) = session.output_rect();
    let rest = Rest::take(&shell);
    shell.show("test-drop-hides");
    expect(hides.id("state")).to_have_text("away");
    let source = text_source(&session, "x");
    grab(&session, &shell, &source);
    shell.pointer().move_to(x + width - 100, y + height - 50);
    expect(hides.id("state")).to_have_text("over");
    shell.hide("test-drop-hides");
    expect(&hides).to_be_hidden();
    release(&shell);
    eventually("the source to be cancelled", || {
        source.count("cancelled") == 1
    });
    assert_eq!(source.count("dropped"), 0);
    drop(source);
    shell.show("test-drop-hides");
    expect(hides.id("state")).to_have_text("away");
    expect(hides.id("drops")).to_have_text("drops 0");
    shell.hide("test-drop-hides");
    rest.assert_kept(&shell);
    assert_a_normal_drop_works(&session, &shell, &window);
}

/// A reload while a drag hovers replaces the windows: the drag ends, and the new windows take the
/// next one.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_under_a_hovering_drag_ends_it() {
    let session = Session::require();
    let (shell, window) = warm_drop_shell(&session);
    let rest = Rest::take(&shell);
    let source = text_source(&session, "x");
    grab(&session, &shell, &source);
    shell.pointer().move_to(50, 60);
    expect(window.id("state")).to_have_text("over");
    shell.reload().expect("the reload");
    window.wait_until_listed();
    release(&shell);
    eventually("the source to be cancelled", || {
        source.count("cancelled") == 1
    });
    drop(source);
    rest.assert_kept(&shell);
    assert_a_normal_drop_works(&session, &shell, &window);
}

// `DragData`: a config reads what a drop carries and builds what a drag offers
// (examples/features/drag-data).
const DRAG_DATA: &str = "examples/features/drag-data";

/// The shell of the `DragData` tests, with the window of the example.
fn drag_data_shell() -> (Shell, atria_e2e::Window) {
    let shell = Shell::builder(SHELL, repo(DRAG_DATA))
        .env("RUST_LOG", "atria_wayland=debug")
        .start();
    let window = shell.window("test-drag-data");
    window.wait_until_listed();
    (shell, window)
}

/// Drops a drag of `types` offering `text` on the example's drop box, and waits for it to end.
fn drop_on_the_example(session: &Session, shell: &Shell, types: &[&str], text: &str) {
    let source = drag_source(
        session,
        types,
        text,
        atria_e2e::Serves::Text,
        atria_e2e::Actions::Copy,
    );
    grab(session, shell, &source);
    // the right half of the window is the drop box
    shell.pointer().move_to(240, 60);
    eventually("the source to hear what was taken", || {
        source.events().contains(&format!("target:{}", types[0])) && source.count("action:copy") > 0
    });
    release(shell);
    eventually("the source to be finished", || {
        source.count("finished") == 1
    });
}

/// What the example shows of the paths of the last drop, without the padding of absent entries.
fn shown_paths(window: &atria_e2e::Window) -> String {
    window.id("paths").text().trim_end().to_owned()
}

/// A dropped text reaches the config as a string.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_dropped_text_is_read_by_the_config() {
    let session = Session::require();
    let (shell, window) = drag_data_shell();
    expect(window.id("target")).to_have_text("text: nothing yet");
    drop_on_the_example(&session, &shell, &[TEXT], "héllo wörld");
    expect(window.id("target")).to_have_text("text: héllo wörld");
    assert_eq!(shown_paths(&window), "paths: 0:");
}

/// A dropped list of files reaches the config as absolute paths, percent-decoded.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn dropped_files_are_read_by_the_config_as_paths() {
    let session = Session::require();
    let (shell, window) = drag_data_shell();
    let files = "file:///tmp/a%20b\r\nfile://localhost/tmp/caf%C3%A9\r\n";
    drop_on_the_example(&session, &shell, &[URI_LIST], files);
    eventually("the paths to show", || {
        shown_paths(&window) == "paths: 2: /tmp/a b /tmp/café"
    });
    expect(window.id("target")).to_have_text("text: ");
}

/// A `DragArea` whose text is offered with `DragData.offer` is dropped on a `DropArea` of the same window,
/// which reads the text, and the drag finishes with an action.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_area_offers_text_to_a_drop_area_in_its_window() {
    let _session = Session::require();
    let (shell, window) = drag_data_shell();
    window.id("source").hover();
    shell.pointer().press(Button::Left);
    // a few moves: the drag starts after the pointer has left the press by a threshold, and
    // once it is the compositor's the window sees it only as a drag, never as the pointer
    shell.pointer().move_to(60, 70);
    shell.pointer().move_to(120, 70);
    shell.pointer().move_to(240, 60);
    expect(window.id("target")).to_have_text("text: nothing yet");
    shell.events().wait_for("drag_out_action_chosen");
    release(&shell);
    expect(window.id("target")).to_have_text("text: carried text");
    expect(window.id("finished")).to_have_text("finished: done");
}

// Drags out of windows: a `DragArea` starts a native drag that other programs and other windows
// of the shell take (docs/guide/how-to/drag-and-drop.md). The kit's drop target is a window in the
// middle of the output, which the misuse tests make end the drag in the ways a program can.
const DRAG_OUT: &str = "crates/runtime/atria/tests/e2e/drag-out";

/// The shell of the drag-out tests, logging what the platform and the framework say.
fn out_shell() -> (Shell, atria_e2e::Window) {
    let shell = Shell::builder(SHELL, repo(DRAG_OUT))
        .env(
            "RUST_LOG",
            "atria_wayland=debug,atria_framework::surfaces=debug",
        )
        .start();
    let window = shell.window("test-drag-out");
    window.wait_until_listed();
    (shell, window)
}

/// A drop target of the kit in the middle of the output, and a point over it.
fn out_target(session: &Session, mode: atria_e2e::DropMode) -> (atria_e2e::DropTarget, (i32, i32)) {
    let (x, y, width, height) = session.output_rect();
    let target = session.open_drop_target(mode, (x + width / 2, y + height / 2));
    (target, (x + width / 2 + 32, y + height / 2 + 32))
}

/// Presses the left button on the element `id` of `window`, moves off it by more than the drag
/// threshold, and waits for the compositor to take the drag.
fn start_drag(shell: &Shell, window: &atria_e2e::Window, id: &str) {
    let mark = shell.events().mark();
    window.id(id).hover();
    shell.pointer().press(Button::Left);
    let (x, y) = atria_e2e::Pointer::position().unwrap_or_default();
    shell.pointer().move_to(x + 8, y);
    shell.pointer().move_to(x + 24, y);
    let created = mark.wait_for("drag_out_created");
    created.mark().wait_for("drag_out_taken");
}

/// Moves the drag over the kit's target and waits for it to have taken the drag with an action.
fn over_target(shell: &Shell, target: &atria_e2e::DropTarget, at: (i32, i32)) {
    shell.pointer().move_to(at.0, at.1);
    eventually("the target to take the drag", || {
        target.count("action:copy") + target.count("action:move") > 0
    });
}

/// How many drags the `DragArea` with `id` reported as ended.
fn finishes(window: &atria_e2e::Window, id: &str) -> u32 {
    window
        .id(id)
        .text()
        .trim_start_matches("finished ")
        .split(':')
        .next()
        .and_then(|count| count.parse().ok())
        .unwrap_or_default()
}

/// What a misuse of a drag out must leave as it found it: no pipe or thread more, every drag and
/// read ended, nothing worse than a `debug` line in the log.
struct OutRest {
    rest: Rest,
}

impl OutRest {
    fn take(shell: &Shell) -> Self {
        Self {
            rest: Rest::take(shell),
        }
    }

    fn assert_kept(&self, shell: &Shell) {
        self.rest.assert_kept(shell);
        eventually("every drag to have ended", || {
            shell.events().count("drag_out_created") == shell.events().count("drag_out_ended")
        });
    }
}

/// What every misuse test checks last: the window still drags a text into a program, which reads
/// it, and reports it finished.
fn assert_a_normal_drag_out_works(session: &Session, shell: &Shell, window: &atria_e2e::Window) {
    let before = finishes(window, "finished");
    let (target, at) = out_target(session, atria_e2e::DropMode::Finish);
    start_drag(shell, window, "source");
    over_target(shell, &target, at);
    release(shell);
    eventually("the target to have read the text", || {
        target
            .read()
            .is_some_and(|(_, text)| text == "carried text")
    });
    eventually("the drag to be reported", || {
        finishes(window, "finished") == before + 1
    });
    expect(window.id("finished")).to_have_text(&format!("finished {}: copy", before + 1));
}

/// A dragged text reaches a program that takes it, which reads it as text and finishes the drag.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_out_of_a_window_reaches_a_program_as_text() {
    let session = Session::require();
    let (shell, window) = out_shell();
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    start_drag(&shell, &window, "source");
    over_target(&shell, &target, at);
    assert!(
        target
            .events()
            .contains(&"target:text/plain;charset=utf-8".to_owned())
    );
    release(&shell);
    eventually("the target to be finished", || {
        target.count("finished") == 1
    });
    assert_eq!(
        target.read(),
        Some((
            "text/plain;charset=utf-8".to_owned(),
            "carried text".to_owned()
        ))
    );
    expect(window.id("finished")).to_have_text("finished 1: copy");
    assert_eq!(shell.events().count("drag_out_created"), 1);
    eventually("the drag to have ended", || {
        shell.events().count("drag_out_ended") == 1
    });
}

/// The events of a drag out arrive in the order it goes: asked for, made, taken by the compositor,
/// given an action, dropped, ended.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_events_of_a_drag_out_arrive_in_order() {
    let session = Session::require();
    let (shell, window) = out_shell();
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    let mark = shell.events().mark();
    start_drag(&shell, &window, "source");
    over_target(&shell, &target, at);
    release(&shell);
    mark.wait_for("drag_out_ended");
    let order: Vec<u64> = [
        "drag_out_requested",
        "drag_out_created",
        "drag_out_taken",
        "drag_out_action_chosen",
        "drag_out_dropped",
        "drag_out_ended",
    ]
    .iter()
    .map(|name| mark.wait_for(name).seq)
    .collect();
    assert!(order.is_sorted_by(|a, b| a < b), "{order:?}");
    assert_eq!(mark.count("drag_out_refused"), 0);
}

/// Without test mode nothing is recorded, not even in the log, and the request is refused.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shell_without_test_mode_records_no_events() {
    let _session = Session::require();
    let shell = Shell::builder(SHELL, repo(DRAG_OUT))
        .env("ATRIA_TEST_MODE", "0")
        .env("RUST_LOG", "trace")
        .start();
    shell.show("test-drag-out-hides");
    eventually("the window to be shown", || {
        shell
            .stats()
            .windows
            .iter()
            .any(|window| window.namespace == "test-drag-out-hides" && window.shown)
    });
    let answer = atria_ipc::send(&atria_ipc::Request::TestEvents { after: 0 }).unwrap();
    assert_matches!(
        answer,
        atria_ipc::Response::Error {
            code: atria_ipc::ErrorCode::TestingOnly,
            ..
        }
    );
    assert!(!shell.log_text().contains("atria_test"));
}

/// Two files dragged out reach a program as a list of file URLs, percent-encoded, one line each.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn dragged_paths_reach_a_program_as_a_list_of_files() {
    let session = Session::require();
    let (shell, window) = out_shell();
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    start_drag(&shell, &window, "files");
    over_target(&shell, &target, at);
    assert!(target.events().contains(&format!("target:{URI_LIST}")));
    release(&shell);
    eventually("the target to be finished", || {
        target.count("finished") == 1
    });
    assert_eq!(
        target.read(),
        Some((
            URI_LIST.to_owned(),
            "file:///tmp/a%20b\r\nfile:///tmp/caf%C3%A9\r\n".to_owned()
        ))
    );
    expect(window.id("files-finished")).to_have_text("finished 1: copy");
}

/// A drag out of one window is dropped in a `DropArea` of another, which reads the text, or the
/// paths, with `DragData`.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_from_one_window_is_dropped_in_another() {
    let session = Session::require();
    let (shell, window) = out_shell();
    let other = shell.window("test-drag-out-other");
    other.wait_until_listed();
    let (x, y, width, _) = session.output_rect();
    // the receiver is the top fifth of the other window
    let over_other = (x + width - 100, y + 20);
    for (id, finished) in [("source", "finished"), ("files", "files-finished")] {
        let before = finishes(&window, finished);
        start_drag(&shell, &window, id);
        let mark = shell.events().mark();
        shell.pointer().move_to(over_other.0, over_other.1);
        expect(other.id("state")).to_have_text("over");
        mark.wait_for("drag_out_action_chosen");
        release(&shell);
        eventually("the drag to be reported", || {
            finishes(&window, finished) == before + 1
        });
    }
    expect(other.id("drops")).to_have_text("drops 2");
    // the second drop carried the paths, and no text
    expect(other.id("text")).to_have_text("text ");
    expect(other.id("paths")).to_have_text("paths 2: /tmp/a b /tmp/café");
    // a window takes a drag with the source's first choice, a move where it allows one
    expect(window.id("finished")).to_have_text("finished 1: move");
    expect(window.id("files-finished")).to_have_text("finished 1: copy");
}

/// A drag that comes back to the window it started in is dropped there, and the drag area reports
/// it as it does a drag that left.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_that_returns_to_its_source_window_is_dropped_there() {
    let _session = Session::require();
    let (shell, window) = out_shell();
    start_drag(&shell, &window, "source");
    let mark = shell.events().mark();
    // the receiver is the top of the right third of the window
    shell.pointer().move_to(350, 20);
    mark.wait_for("drag_out_action_chosen");
    expect(window.id("state")).to_have_text("over");
    release(&shell);
    expect(window.id("drops")).to_have_text("drops 1");
    expect(window.id("text")).to_have_text("text carried text");
    expect(window.id("finished")).to_have_text("finished 1: move");
    expect(window.id("state")).to_have_text("away");
}

/// A drag that goes out and back with no release, over a program, over its own window and over
/// nothing, and is let go over nothing, leaves nothing behind and is reported cancelled once.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_drag_out_and_back_without_a_release_leaves_nothing_behind() {
    let session = Session::require();
    let (shell, window) = out_shell();
    assert_a_normal_drag_out_works(&session, &shell, &window);
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    let rest = OutRest::take(&shell);
    let (_, _, width, height) = session.output_rect();
    start_drag(&shell, &window, "source");
    for _ in 0..3 {
        shell.pointer().move_to(at.0, at.1);
        shell.pointer().move_to(350, 20);
        shell.pointer().move_to(width - 20, height - 20);
    }
    let finished = finishes(&window, "finished");
    release(&shell);
    eventually("the drag to be reported cancelled", || {
        finishes(&window, "finished") == finished + 1
    });
    expect(window.id("finished")).to_have_text(&format!("finished {}: none", finished + 1));
    assert_eq!(target.count("dropped"), 0);
    assert_eq!(window.id("drops").text(), "drops 0");
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A drag let go over nothing is cancelled by the compositor, and its drag area hears none once.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_cancelled_drag_out_is_reported_once() {
    let session = Session::require();
    let (shell, window) = out_shell();
    assert_a_normal_drag_out_works(&session, &shell, &window);
    let rest = OutRest::take(&shell);
    let finished = finishes(&window, "finished");
    start_drag(&shell, &window, "source");
    let (x, y, width, height) = session.output_rect();
    shell.pointer().move_to(x + width - 30, y + height - 30);
    release(&shell);
    eventually("the drag to be reported", || {
        finishes(&window, "finished") == finished + 1
    });
    expect(window.id("finished")).to_have_text(&format!("finished {}: none", finished + 1));
    rest.assert_kept(&shell);
    assert_eq!(finishes(&window, "finished"), finished + 1);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A target that takes the drop and never says it is done holds the source: after ten seconds the
/// drag is given up and the source is gone. A second drag in the meantime goes on inside the
/// window.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_target_that_never_finishes_is_given_up_after_ten_seconds_and_a_second_drag_stays_in_the_window()
 {
    let session = Session::require();
    let (shell, window) = out_shell();
    assert_a_normal_drag_out_works(&session, &shell, &window);
    let rest = OutRest::take(&shell);
    let finished = finishes(&window, "finished");
    let (target, at) = out_target(&session, atria_e2e::DropMode::Never);
    start_drag(&shell, &window, "source");
    over_target(&shell, &target, at);
    release(&shell);
    eventually("the target to hold the drop", || {
        target.count("holding") == 1
    });
    assert_eq!(finishes(&window, "finished"), finished);
    // the second drag is the window's own: it can't start a native one before the first ends
    let mark = shell.events().mark();
    window.id("source").hover();
    shell.pointer().press(Button::Left);
    shell.pointer().move_to(60, 70);
    shell.pointer().move_to(120, 70);
    mark.wait_for_with("drag_out_refused", |fields| {
        fields.get("reason").and_then(serde_json::Value::as_str) == Some("Busy")
    });
    shell.pointer().move_to(350, 20);
    expect(window.id("state")).to_have_text("over");
    release(&shell);
    expect(window.id("drops")).to_have_text("drops 1");
    expect(window.id("finished")).to_have_text(&format!("finished {}: move", finished + 1));
    // the first one gives up ten seconds after its drop; its drag area was told by the drag that
    // ended in the window, which takes what the first would have reported
    let started = Instant::now();
    atria_e2e::eventually_within(Duration::from_secs(15), "the drag to be given up", || {
        shell.events().count("drag_out_timed_out") == 1
    });
    assert!(
        started.elapsed() > Duration::from_secs(5),
        "given up too soon"
    );
    assert_eq!(finishes(&window, "finished"), finished + 1);
    rest.assert_kept(&shell);
    drop(target);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A target that hangs up after the drop ends the drag cancelled.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_target_that_dies_after_the_drop_ends_the_drag() {
    let session = Session::require();
    let (shell, window) = out_shell();
    assert_a_normal_drag_out_works(&session, &shell, &window);
    let rest = OutRest::take(&shell);
    let finished = finishes(&window, "finished");
    let (target, at) = out_target(&session, atria_e2e::DropMode::Dies);
    start_drag(&shell, &window, "source");
    over_target(&shell, &target, at);
    release(&shell);
    eventually("the target to die", || target.count("died") == 1);
    eventually("the drag to be reported", || {
        finishes(&window, "finished") == finished + 1
    });
    expect(window.id("finished")).to_have_text(&format!("finished {}: none", finished + 1));
    drop(target);
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A start with a second button held can't be the compositor's: the drag goes on inside the window,
/// where it is dropped as ever.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_start_with_a_second_button_held_goes_on_in_the_window() {
    let session = Session::require();
    let (shell, window) = out_shell();
    assert_a_normal_drag_out_works(&session, &shell, &window);
    let rest = OutRest::take(&shell);
    let finished = finishes(&window, "finished");
    let created = shell.events().count("drag_out_created");
    let mark = shell.events().mark();
    window.id("source").hover();
    // the right button first: the left one then starts the drag area's press with two buttons down
    shell.pointer().press(Button::Right);
    shell.pointer().press(Button::Left);
    shell.pointer().move_to(60, 70);
    shell.pointer().move_to(120, 70);
    mark.wait_for("drag_out_refused");
    shell.pointer().move_to(350, 20);
    expect(window.id("state")).to_have_text("over");
    release(&shell);
    shell.pointer().release(Button::Right);
    expect(window.id("drops")).to_have_text("drops 1");
    expect(window.id("finished")).to_have_text(&format!("finished {}: move", finished + 1));
    assert_eq!(shell.events().count("drag_out_created"), created);
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A window asked to hide, toggle, hide itself or give way to its group while its own drag is under
/// way stays shown, and hides once when the drag ends; a show in between cancels the hide.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_asked_to_hide_mid_drag_hides_when_the_drag_ends() {
    let session = Session::require();
    let (shell, window) = out_shell();
    let hides = shell.window("test-drag-out-hides");
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    let rest = OutRest::take(&shell);
    let waits = |shell: &Shell| shell.events().count("hide_deferred");
    shell.show("test-drag-out-hides");
    expect(&hides).to_be_shown();
    // a hide and a show before the end: the last request wins
    start_drag(&shell, &hides, "source");
    shell.hide("test-drag-out-hides");
    shell.show("test-drag-out-hides");
    assert_eq!(waits(&shell), 1);
    expect(&hides).to_be_shown();
    over_target(&shell, &target, at);
    release(&shell);
    eventually("the drag to be reported", || {
        finishes(&hides, "finished") == 1
    });
    expect(&hides).to_be_shown();
    // a hide and a toggle, which hides a window that is asked to be shown: it goes when the drag
    // has ended
    let mut waited = waits(&shell);
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    start_drag(&shell, &hides, "source");
    shell.hide("test-drag-out-hides");
    shell.toggle("test-drag-out-hides");
    assert_eq!(waits(&shell), waited + 2);
    expect(&hides).to_be_shown();
    over_target(&shell, &target, at);
    release(&shell);
    expect(&hides).to_be_hidden();
    waited = waits(&shell);
    // toggling it shows it again, and nothing waits
    shell.toggle("test-drag-out-hides");
    expect(&hides).to_be_shown();
    assert_eq!(waits(&shell), waited);
    shell.hide("test-drag-out-hides");
    expect(&hides).to_be_hidden();
    drop(target);
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A window that hides itself after a time, with a drag under way when the time is up, stays and
/// hides when the drag ends.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_hides_after_a_time_waits_for_its_drag() {
    let session = Session::require();
    let (shell, window) = out_shell();
    let timed = shell.window("test-drag-out-timed");
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    let rest = OutRest::take(&shell);
    let mark = shell.events().mark();
    shell.show("test-drag-out-timed");
    expect(&timed).to_be_shown();
    start_drag(&shell, &timed, "source");
    over_target(&shell, &target, at);
    mark.wait_for("hide_deferred");
    expect(&timed).to_be_shown();
    release(&shell);
    eventually("the drag to be reported", || {
        finishes(&timed, "finished") == 1
    });
    expect(&timed).to_be_hidden();
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A window whose group-mate is shown while its own drag is under way stays, and goes when the
/// drag ends.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_hidden_by_its_group_mid_drag_waits_for_its_drag() {
    let session = Session::require();
    let (shell, window) = out_shell();
    let first = shell.window("test-drag-out-a");
    let second = shell.window("test-drag-out-b");
    let (target, at) = out_target(&session, atria_e2e::DropMode::Finish);
    let rest = OutRest::take(&shell);
    shell.show("test-drag-out-a");
    expect(&first).to_be_shown();
    start_drag(&shell, &first, "source");
    shell.show("test-drag-out-b");
    expect(&second).to_be_shown();
    expect(&first).to_be_shown();
    over_target(&shell, &target, at);
    release(&shell);
    expect(&first).to_be_hidden();
    expect(&second).to_be_shown();
    shell.hide("test-drag-out-b");
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A reload while a drag is under way ends it: the old window hears the drag cancelled, if it is
/// still there, and the new windows drag again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_mid_drag_ends_the_drag() {
    let session = Session::require();
    let (shell, window) = out_shell();
    assert_a_normal_drag_out_works(&session, &shell, &window);
    let rest = OutRest::take(&shell);
    start_drag(&shell, &window, "source");
    let mark = shell.events().mark();
    shell
        .reload()
        .unwrap_or_else(|error| panic!("reload: {error}"));
    mark.wait_for("drag_out_ended");
    release(&shell);
    let window = shell.window("test-drag-out");
    window.wait_until_listed();
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// An output that goes while a drag started on it is under way leaves the drag to its end: the
/// compositor keeps it, and it ends cancelled or dropped as the pointer says.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_output_unplugged_mid_drag_leaves_the_drag_to_end() {
    let session = Session::require();
    let _outputs = session.keep_outputs();
    let (shell, window) = out_shell();
    let output = session.create_output();
    let each = shell.window("test-drag-out-each").on_output(&output);
    each.wait_until_listed();
    let rest = OutRest::take(&shell);
    start_drag(&shell, &each, "source");
    session.unplug_output(&output);
    eventually("the output to be gone", || {
        !session.outputs().contains(&output)
    });
    let (x, y, width, height) = session.output_rect();
    shell.pointer().move_to(x + width - 30, y + height - 30);
    release(&shell);
    eventually("the drag to have ended", || {
        shell.events().count("drag_out_created") == shell.events().count("drag_out_ended")
    });
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

/// A target that asks a hundred times for a text longer than a pipe holds, and reads none of it
/// for a while, costs the shell at most sixteen writers, and no pipe or thread once it is over.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_hundred_requests_for_a_dragged_text_are_answered_within_the_limit() {
    let session = Session::require();
    let (shell, window) = out_shell();
    assert_a_normal_drag_out_works(&session, &shell, &window);
    let rest = OutRest::take(&shell);
    let finished = finishes(&window, "finished");
    // more than a pipe holds (twelve bytes thirteen times over), so that every request is a write
    // that has to wait
    for _ in 0..13 {
        shell.call("grow", &[]);
    }
    let (target, at) = out_target(&session, atria_e2e::DropMode::Greedy);
    start_drag(&shell, &window, "source");
    over_target(&shell, &target, at);
    release(&shell);
    eventually("the target to have asked a hundred times", || {
        target.count("asked:100") == 1
    });
    eventually("the drag to be reported", || {
        finishes(&window, "finished") == finished + 1
    });
    assert!(
        shell.events().count("too_many_readers") >= 1,
        "no request was left unanswered"
    );
    // the readers close a moment after: the writers fail, and nothing is left
    eventually("the writers to be gone", || {
        shell.footprint().fds <= rest.rest.footprint.fds
    });
    drop(target);
    shell.call("reset", &[]);
    rest.assert_kept(&shell);
    assert_a_normal_drag_out_works(&session, &shell, &window);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_locks_are_off_in_a_window_without_the_keyboard_where_no_keyboard_is_readable() {
    let _session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/lock-keys"));
    // the session's keyboard directory is empty: only the compositor could set the locks
    expect(shell.window("test-lock-keys").id("locks")).to_have_text("caps off num off");
}

/// A stroke drawn with the pointer shows in the tiles of the output it crosses, and undo clears it
/// again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_stroke_is_drawn_into_the_tiles_and_undo_clears_it() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo("examples/features/sketch"));
    let window = shell.window("test-sketch");
    expect(&window).to_be_hidden();
    shell.call("draw", &[]);
    expect(&window).to_be_shown();

    let pointer = shell.pointer();
    pointer.move_to(100, 100);
    expect(&window).to_have_keyboard();
    pointer.press(Button::Left);
    pointer.sweep(&[(100, 100), (300, 100)], 4);
    pointer.release(Button::Left);

    // the pen's default colour, 5 pixels wide on a row that the line sits on
    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few thousand"
    )]
    let to_pixel = |logical: i32| (f64::from(logical) * scale).round() as u32;
    let on_stroke =
        || session.pixel(&output, to_pixel(200), to_pixel(100) + 1) == [0xe8, 0x40, 0x46];
    eventually("the stroke to be drawn", on_stroke);

    shell.keyboard().chord("Ctrl+z");
    eventually("the stroke to be gone", || !on_stroke());
}

/// While a stroke is drawn on one output, cytria's drawing window on another has nothing new to
/// show: its frames without damage count as presented, so no raster job waits out the fallback.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_with_nothing_new_to_show_holds_no_raster_job_back() {
    let session = Session::require();
    let _outputs = session.keep_outputs();
    let first = session.outputs().remove(0);
    let other = session.create_output();
    let shell = Shell::builder(SHELL, repo("examples/cytria"))
        .env("RUST_LOG", "info,atria_sketch=debug")
        .start();
    let window = shell.window("atria-drawing").on_output(&first);
    window.wait_until_listed();
    shell.call("drawing", &["activate"]);
    expect(&window).to_be_shown();
    expect(&shell.window("atria-drawing").on_output(&other)).to_be_shown();

    let pointer = shell.pointer();
    pointer.move_to(300, 500);
    expect(&window).to_have_keyboard();
    pointer.press(Button::Left);
    let fallbacks = || shell.log_count("presented a frame within");
    let before = fallbacks();
    // a move a frame (the brush follows the pointer) for about a second: each raster job waited
    // the fallback before
    for x in (310..=900).step_by(10) {
        let mark = shell.events().mark();
        pointer.move_to(x, 500);
        mark.wait_for("frame_committed");
    }
    let waited = fallbacks() - before;
    pointer.release(Button::Left);
    assert!(waited <= 2, "{waited} raster jobs waited out the fallback");
}

/// Two canvases show at once, and a stroke on one leaves the other's alone.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn two_canvases_show_at_once_and_each_keeps_its_own_strokes() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo("examples/features/sketch"));
    let window = shell.window("test-sketch");
    shell.call("draw", &[]);
    expect(&window).to_be_shown();

    let pointer = shell.pointer();
    let keyboard = shell.keyboard();
    pointer.move_to(100, 100);
    expect(&window).to_have_keyboard();
    pointer.press(Button::Left);
    pointer.sweep(&[(100, 100), (300, 100)], 4);
    pointer.release(Button::Left);
    // the board is the other canvas
    keyboard.chord("b");
    pointer.move_to(100, 200);
    pointer.press(Button::Left);
    pointer.sweep(&[(100, 200), (300, 200)], 4);
    pointer.release(Button::Left);

    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few thousand"
    )]
    let to_pixel = |logical: i32| (f64::from(logical) * scale).round() as u32;
    let drawn_at =
        |y: i32| session.pixel(&output, to_pixel(200), to_pixel(y) + 1) == [0xe8, 0x40, 0x46];
    eventually("both strokes to be drawn", || {
        drawn_at(100) && drawn_at(200)
    });

    // undo takes back the board's stroke, and the desktop's stays
    keyboard.chord("Ctrl+z");
    eventually("the board's stroke to be gone", || !drawn_at(200));
    assert!(drawn_at(100), "the desktop's stroke stays");
}

/// A drawn rectangle is selected and a corner of it dragged: the new right edge is drawn and the
/// old one is gone.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_selected_rectangle_is_resized_by_dragging_its_corner() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo("examples/features/sketch"));
    let window = shell.window("test-sketch");
    shell.call("draw", &[]);
    expect(&window).to_be_shown();

    let pointer = shell.pointer();
    let keyboard = shell.keyboard();
    pointer.move_to(100, 100);
    expect(&window).to_have_keyboard();
    keyboard.chord("r");
    pointer.press(Button::Left);
    pointer.sweep(&[(100, 100), (200, 150)], 4);
    pointer.release(Button::Left);

    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few thousand"
    )]
    let to_pixel = |logical: i32| (f64::from(logical) * scale).round() as u32;
    let drawn_at =
        |x: i32, y: i32| session.pixel(&output, to_pixel(x), to_pixel(y)) == [0xe8, 0x40, 0x46];
    eventually("the rectangle to be drawn", || drawn_at(200, 125));

    // select it on its left edge, then take its bottom right corner: the outline stands 4 pixels
    // off the stroke, whose half width is 2.5
    keyboard.chord("s");
    pointer.move_to(100, 125);
    pointer.press(Button::Left);
    pointer.release(Button::Left);
    pointer.move_to(206, 156);
    pointer.press(Button::Left);
    pointer.sweep(&[(206, 156), (306, 206)], 4);
    pointer.release(Button::Left);

    eventually("the new right edge to be drawn", || drawn_at(300, 150));
    eventually("the old right edge to be gone", || !drawn_at(200, 125));
}

/// A text typed with the text tool is drawn into the tiles, and undo clears it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_typed_text_is_drawn_into_the_tiles_and_undo_clears_it() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo("examples/features/sketch"));
    let window = shell.window("test-sketch");
    shell.call("draw", &[]);
    expect(&window).to_be_shown();

    let pointer = shell.pointer();
    let keyboard = shell.keyboard();
    pointer.move_to(100, 100);
    expect(&window).to_have_keyboard();
    keyboard.chord("x");
    pointer.press(Button::Left);
    pointer.release(Button::Left);
    // the keys go to the text once the config knows it is typed
    expect(window.id("caret")).to_be_visible();
    keyboard.type_text("HHHH");
    keyboard.key("Return");

    // the text's default colour, in the box around (100, 100) that its first line fills
    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few thousand"
    )]
    let to_pixel = |logical: i32| (f64::from(logical) * scale).round() as u32;
    let drawn = || {
        (100..140).any(|x| {
            (90..110)
                .any(|y| session.pixel(&output, to_pixel(x), to_pixel(y)) == [0xe8, 0x40, 0x46])
        })
    };
    eventually("the text to be drawn", drawn);

    keyboard.chord("Ctrl+z");
    eventually("the text to be gone", || !drawn());
}
