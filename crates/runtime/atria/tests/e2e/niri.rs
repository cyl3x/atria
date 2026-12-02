//! The niri backend against a real niri (docs/testing.md, "niri"): `Compositor`'s windows and
//! workspaces, its actions and the `Niri` global. The config is `e2e/niri`. A test returns at once
//! in a session of another compositor.

use std::os::unix::net::UnixListener;

use atria_e2e::{Compositor, Session, Shell, Window, eventually, expect, repo};
use serde_json::Value;

use super::SHELL;

const CONFIG: &str = "crates/runtime/atria/tests/e2e/niri";

/// The session, when it runs niri.
fn niri() -> Option<Session> {
    let session = Session::require();
    if session.compositor() == Compositor::Niri {
        Some(session)
    } else {
        eprintln!("e2e niri: skipped, the session runs another compositor");
        None
    }
}

fn started() -> (Shell, Window) {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let strip = shell.window("test-niri");
    expect(strip.id("count")).to_have_text("0 windows");
    (shell, strip)
}

/// A row of the strip's window list.
#[derive(Debug)]
struct Row {
    title: String,
    app_id: String,
    id: String,
    workspace: String,
    output: String,
    rect: String,
    floating: bool,
    focused: bool,
    visible: bool,
}

/// The texts of `prefix-0`, `prefix-1`, … in one look: niri drops an empty workspace on its own,
/// so a row can go between two.
fn rows(strip: &Window, prefix: &str) -> Vec<String> {
    let mut found: Vec<(usize, String)> = strip
        .elements()
        .expect("the strip's elements")
        .into_iter()
        .filter_map(|element| {
            let index = element.id.strip_prefix(prefix)?.strip_prefix('-')?;
            Some((index.parse().ok()?, element.label))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, text)| text).collect()
}

fn windows(strip: &Window) -> Vec<Row> {
    rows(strip, "window")
        .iter()
        .map(|line| {
            let field: Vec<&str> = line.split('|').collect();
            assert_eq!(field.len(), 10, "{line}");
            Row {
                title: field[0].to_owned(),
                app_id: field[1].to_owned(),
                id: field[2].to_owned(),
                workspace: field[3].to_owned(),
                output: field[4].to_owned(),
                rect: field[5].to_owned(),
                floating: field[6] == "floating",
                focused: field[7] == "focused",
                visible: field[8] == "visible",
            }
        })
        .collect()
}

fn window(strip: &Window, title: &str) -> Option<Row> {
    windows(strip).into_iter().find(|row| row.title == title)
}

/// The workspace ids the strip lists, in its order.
fn workspace_ids(strip: &Window) -> Vec<String> {
    rows(strip, "workspace")
        .iter()
        .filter_map(|row| row.split('|').next().map(str::to_owned))
        .collect()
}

/// `niri msg --json SUBJECT`.
fn json(session: &Session, subject: &str) -> Value {
    serde_json::from_str(&session.niri(&["--json", subject])).expect("niri's JSON")
}

fn client(session: &Session, title: &str) -> Value {
    json(session, "windows")
        .as_array()
        .and_then(|clients| clients.iter().find(|c| c["title"] == title).cloned())
        .unwrap_or_else(|| panic!("niri lists no window {title:?}"))
}

/// A number of niri's layout, in whole pixels.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a window's size and place are a few thousand pixels"
)]
fn pixels(value: &Value) -> i64 {
    value.as_f64().expect("a number").round() as i64
}

/// The id niri gave the workspace that is focused.
fn focused_workspace(session: &Session) -> u64 {
    json(session, "workspaces")
        .as_array()
        .and_then(|all| all.iter().find(|w| w["is_focused"] == true))
        .and_then(|w| w["id"].as_u64())
        .expect("a focused workspace")
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn a_window_is_listed_with_its_title_app_id_workspace_and_a_niri_id() {
    let Some(session) = niri() else { return };
    let (_shell, strip) = started();
    expect(strip.id("niri")).to_have_text("available");
    let _one = session.open_window_as("e2e-niri-one", "niri one");
    expect(strip.id("count")).to_have_text("1 windows");
    let _two = session.open_window_as("e2e-niri-two", "niri two");
    expect(strip.id("count")).to_have_text("2 windows");

    // the last window opened has the focus, so it is first
    let listed = windows(&strip);
    assert_eq!(listed[0].title, "niri two", "{listed:?}");
    assert!(listed[0].focused && !listed[1].focused, "{listed:?}");

    let output = session.outputs().remove(0);
    for row in &listed {
        let niri = client(&session, &row.title);
        assert_eq!(row.id, format!("niri:{}", niri["id"]), "{row:?}");
        assert_eq!(row.app_id, niri["app_id"].as_str().unwrap(), "{row:?}");
        assert_eq!(
            row.workspace,
            niri["workspace_id"].as_u64().unwrap().to_string(),
            "{row:?}"
        );
        assert_eq!(row.output, output);
        assert!(!row.floating, "{row:?}");
    }
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn a_floating_window_has_its_geometry_and_a_tiled_one_is_hidden() {
    let Some(session) = niri() else { return };
    let (shell, strip) = started();
    let _window = session.open_window("niri geometry");
    expect(strip.id("count")).to_have_text("1 windows");

    // niri 26.04 gives a position only to a floating window, so a tiled one is not drawn
    let tiled = window(&strip, "niri geometry").expect("listed");
    assert!(!tiled.visible, "{tiled:?}");
    let layout = &client(&session, "niri geometry")["layout"];
    assert_eq!(layout["tile_pos_in_workspace_view"], Value::Null);
    let size = |axis: usize| pixels(&layout["tile_size"][axis]);
    assert_eq!(
        tiled.rect,
        format!("0,0 {}x{}", size(0), size(1)),
        "{tiled:?}"
    );

    shell.call("float", &["niri geometry", "on"]);
    eventually("the window to float with a position", || {
        window(&strip, "niri geometry").is_some_and(|row| row.floating && row.visible)
    });
    let floating = window(&strip, "niri geometry").expect("listed");
    assert_eq!(client(&session, "niri geometry")["is_floating"], true);
    let layout = &client(&session, "niri geometry")["layout"];
    let at = |axis: usize| pixels(&layout["tile_pos_in_workspace_view"][axis]);
    let size = |axis: usize| pixels(&layout["tile_size"][axis]);
    assert_eq!(
        floating.rect,
        format!("{},{} {}x{}", at(0), at(1), size(0), size(1)),
        "{floating:?} against {layout}"
    );

    shell.call("float", &["niri geometry", "off"]);
    eventually("the window to tile", || {
        window(&strip, "niri geometry").is_some_and(|row| !row.floating && !row.visible)
    });
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn the_focus_order_follows_the_focus_and_activate_focuses_a_window() {
    let Some(session) = niri() else { return };
    let (shell, strip) = started();
    let _one = session.open_window("niri first");
    expect(strip.id("count")).to_have_text("1 windows");
    let _two = session.open_window("niri second");
    expect(strip.id("count")).to_have_text("2 windows");
    let _three = session.open_window("niri third");
    expect(strip.id("count")).to_have_text("3 windows");
    let order = |strip: &Window| -> Vec<String> {
        windows(strip).into_iter().map(|row| row.title).collect()
    };
    assert_eq!(order(&strip), ["niri third", "niri second", "niri first"]);

    shell.call("activate", &["niri first"]);
    eventually("the first window to be focused", || {
        order(&strip) == ["niri first", "niri third", "niri second"]
    });
    assert_eq!(session.focused_window().as_deref(), Some("niri first"));
    assert!(window(&strip, "niri first").unwrap().focused);

    shell.call("activate", &["niri second"]);
    eventually("the second window to be focused", || {
        order(&strip) == ["niri second", "niri first", "niri third"]
    });
    assert_eq!(session.focused_window().as_deref(), Some("niri second"));
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn workspaces_are_activated_and_a_window_is_moved_without_the_focus() {
    let Some(session) = niri() else { return };
    let (shell, strip) = started();
    let _window = session.open_window("niri workspace");
    expect(strip.id("count")).to_have_text("1 windows");
    // a window on the first workspace makes niri keep an empty one after it
    eventually("an empty workspace after the first", || {
        workspace_ids(&strip).len() == 2
    });
    let first = focused_workspace(&session).to_string();
    let other = workspace_ids(&strip)
        .into_iter()
        .find(|id| *id != first)
        .expect("a second workspace");
    assert_eq!(window(&strip, "niri workspace").unwrap().workspace, first);

    shell.call("move", &["niri workspace", &other]);
    eventually("the window to be on the other workspace", || {
        window(&strip, "niri workspace").is_some_and(|row| row.workspace == other)
    });
    assert_eq!(
        client(&session, "niri workspace")["workspace_id"].to_string(),
        other
    );
    assert_eq!(focused_workspace(&session).to_string(), first);

    shell.call("go", &[&other]);
    eventually("the other workspace to be focused", || {
        focused_workspace(&session).to_string() == other
    });
    let focused = |strip: &Window| {
        rows(strip, "workspace")
            .into_iter()
            .find(|row| row.contains("|focused|"))
            .map(|row| row.split('|').next().unwrap().to_owned())
    };
    eventually("the list to follow the focus", || {
        focused(&strip).as_deref() == Some(other.as_str())
    });
    assert!(window(&strip, "niri workspace").unwrap().focused);
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn a_window_is_closed_by_its_id() {
    let Some(session) = niri() else { return };
    let (shell, strip) = started();
    let window = session.open_window("niri closing");
    expect(strip.id("count")).to_have_text("1 windows");
    let _kept = session.open_window("niri kept");
    expect(strip.id("count")).to_have_text("2 windows");

    // niri asks the client to close; the kit's client ends with its window
    shell.call("shut", &["niri closing"]);
    expect(strip.id("count")).to_have_text("1 windows");
    assert!(self::window(&strip, "niri closing").is_none());
    assert!(self::window(&strip, "niri kept").is_some());
    drop(window);
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn the_keyboard_layouts_are_read_and_switched() {
    let Some(session) = niri() else { return };
    let (shell, strip) = started();
    let layouts = |strip: &Window| -> Vec<String> {
        rows(strip, "layout")
            .iter()
            .filter_map(|row| row.split('|').next().map(str::to_owned))
            .collect()
    };
    // the session's niri has the two layouts of its config (`us,de`)
    eventually("the layouts to be listed", || {
        layouts(&strip) == ["us", "de"]
    });
    expect(strip.id("layout")).to_have_text("us");

    shell.call("set-layout", &["de"]);
    expect(strip.id("layout")).to_have_text("de");
    assert_eq!(json(&session, "keyboard-layouts")["current_idx"], 1);

    // a switch made outside atria shows
    session.niri(&["action", "switch-layout", "prev"]);
    expect(strip.id("layout")).to_have_text("us");
    session.niri(&["action", "switch-layout", "next"]);
    expect(strip.id("layout")).to_have_text("de");
    session.niri(&["action", "switch-layout", "next"]);
    expect(strip.id("layout")).to_have_text("us");
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn the_overview_follows_niri_and_is_set_from_the_shell() {
    let Some(session) = niri() else { return };
    let (shell, strip) = started();
    expect(strip.id("overview")).to_have_text("overview closed");

    shell.call("set-overview", &["on"]);
    expect(strip.id("overview")).to_have_text("overview open");
    assert_eq!(json(&session, "overview-state")["is_open"], true);
    shell.call("set-overview", &["off"]);
    expect(strip.id("overview")).to_have_text("overview closed");
    assert_eq!(json(&session, "overview-state")["is_open"], false);

    // opened by niri itself
    session.niri(&["action", "open-overview"]);
    expect(strip.id("overview")).to_have_text("overview open");
    session.niri(&["action", "close-overview"]);
    expect(strip.id("overview")).to_have_text("overview closed");
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn an_action_runs_as_json_and_a_bad_one_is_logged() {
    let Some(session) = niri() else { return };
    let (shell, strip) = started();
    let _window = session.open_window("niri action");
    expect(strip.id("count")).to_have_text("1 windows");
    assert!(!window(&strip, "niri action").unwrap().floating);

    shell.call("run", &[r#"{"MoveWindowToFloating":{"id":null}}"#]);
    eventually("the focused window to float", || {
        window(&strip, "niri action").is_some_and(|row| row.floating)
    });
    assert_eq!(client(&session, "niri action")["is_floating"], true);

    assert_eq!(shell.log_count("a niri action is one JSON object"), 0);
    shell.call("run", &["not json"]);
    eventually("the warning", || {
        shell.log_count("a niri action is one JSON object") == 1
    });
    expect(strip.id("niri")).to_have_text("available");
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn a_stale_niri_socket_leaves_the_global_unavailable_and_the_protocols_serve_compositor() {
    let Some(_session) = niri() else { return };
    // a socket file nobody listens on: a user manager that outlives a niri session keeps it
    let dir = tempfile::tempdir().expect("tempdir");
    let stale = dir.path().join("niri.sock");
    drop(UnixListener::bind(&stale).expect("a socket"));
    assert!(stale.exists());
    let shell = Shell::builder(SHELL, repo(CONFIG))
        .env("NIRI_SOCKET", stale.to_str().expect("a path"))
        .start();
    let strip = shell.window("test-niri");
    expect(strip.id("niri")).to_have_text("unavailable: not configured");
    // no IPC compositor answers, so the protocols serve `Compositor`
    expect(strip.id("count")).to_have_text("0 windows");
}

#[test]
#[ignore = "end-to-end: runs in a niri session (docs/testing.md)"]
fn the_chooser_offers_outputs_only_and_answers_one() {
    let Some(session) = niri() else { return };
    let shell = Shell::start(SHELL, repo("examples/features/chooser"));
    let window = shell.window("atria-chooser");
    let answers = shell.dir().join("chooser-answer");
    let _target = session.open_window("chooser target");
    let output = session.outputs().remove(0);

    let mut call = super::ask_the_chooser(&answers);
    expect(&window).to_be_shown();
    let tile = window.role("button").with_label(&output);
    expect(tile.clone()).to_be_visible();
    // niri 26.04 has no `ext-foreign-toplevel-image-capture-source`: a window can't be shared
    expect(window.role("button").with_label("chooser target")).to_have_count(0);
    eventually("the answer", || {
        if call.try_wait().ok().flatten().is_some() {
            return true;
        }
        if window.stats().is_some_and(|stats| stats.shown) {
            tile.click();
        }
        false
    });
    let answer = std::fs::read_to_string(&answers).expect("the answer");
    assert_eq!(answer.trim(), format!("Monitor: {output}"));
}
