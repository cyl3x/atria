//! The Hyprland backend against a real Hyprland (docs/testing.md, "Hyprland"): `Compositor`'s
//! windows and workspaces, its actions, the `event` dispatcher and layer shell. The config is
//! `e2e/hyprland`. A test returns at once in a session of another compositor.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use atria_e2e::{Compositor, Session, Shell, Window, eventually, eventually_within, expect, repo};
use serde_json::Value;

use super::{SHELL, wait};

const CONFIG: &str = "crates/runtime/atria/tests/e2e/hyprland";

/// The session, when it runs Hyprland.
fn hyprland() -> Option<Session> {
    let session = Session::require();
    if session.compositor() == Compositor::Hyprland {
        Some(session)
    } else {
        eprintln!("e2e hyprland: skipped, the session runs another compositor");
        None
    }
}

fn started() -> (Shell, Window) {
    let shell = Shell::start(SHELL, repo(CONFIG));
    let strip = shell.window("test-hyprland");
    expect(strip.id("count")).to_have_text("0 windows");
    (shell, strip)
}

/// A row of the strip's window list.
#[derive(Debug)]
struct Row {
    title: String,
    id: String,
    workspace: String,
    output: String,
    rect: String,
    floating: bool,
    fullscreen: bool,
    focused: bool,
}

/// The texts of `prefix-0`, `prefix-1`, … in one look: Hyprland drops an empty workspace on its
/// own, so a row can go between two.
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
            assert_eq!(field.len(), 9, "{line}");
            Row {
                title: field[0].to_owned(),
                id: field[1].to_owned(),
                workspace: field[2].to_owned(),
                output: field[3].to_owned(),
                rect: field[4].to_owned(),
                floating: field[5] == "floating",
                fullscreen: field[6] == "fullscreen",
                focused: field[7] == "focused",
            }
        })
        .collect()
}

fn window(strip: &Window, title: &str) -> Option<Row> {
    windows(strip).into_iter().find(|row| row.title == title)
}

/// `hyprctl -j SUBJECT`.
fn json(session: &Session, subject: &str) -> Value {
    serde_json::from_str(&session.hyprctl(&["-j", subject])).expect("hyprctl's JSON")
}

fn client(session: &Session, title: &str) -> Value {
    json(session, "clients")
        .as_array()
        .and_then(|clients| clients.iter().find(|c| c["title"] == title).cloned())
        .unwrap_or_else(|| panic!("Hyprland lists no client {title:?}"))
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_window_is_listed_with_the_toplevels_id_its_workspace_and_its_geometry() {
    let Some(session) = hyprland() else { return };
    let (_shell, strip) = started();
    let _one = session.open_window("hypr one");
    expect(strip.id("count")).to_have_text("1 windows");
    let _two = session.open_window("hypr two");
    expect(strip.id("count")).to_have_text("2 windows");

    // the last window opened has the focus, so it is first
    let listed = windows(&strip);
    assert_eq!(listed[0].title, "hypr two", "{listed:?}");
    assert!(listed[0].focused && !listed[1].focused, "{listed:?}");

    // the ids Toplevels has, which is what Capture takes
    let mut ids: Vec<String> = listed.iter().map(|row| row.id.clone()).collect();
    let mut toplevels = rows(&strip, "toplevel");
    ids.sort();
    toplevels.sort();
    assert_eq!(ids, toplevels);

    // Hyprland's own record of the window: its workspace and its box, which the list gives from
    // the workspace's origin: the monitor's corner less what the bar reserves there
    let output = session.outputs().remove(0);
    let monitor = &json(&session, "monitors")[0];
    let origin = |axis: usize| {
        let position = monitor[["x", "y"][axis]].as_i64().unwrap();
        // `reserved` is left, top, right, bottom
        position + monitor["reserved"][axis].as_i64().unwrap()
    };
    assert_eq!(
        monitor["reserved"][1], 40,
        "the config's bar reserves 40 at the top"
    );
    for row in &listed {
        let hypr = client(&session, &row.title);
        assert_eq!(row.workspace, hypr["workspace"]["name"].as_str().unwrap());
        assert_eq!(row.output, output);
        let at = |axis: usize| hypr["at"][axis].as_i64().unwrap() - origin(axis);
        let size = |axis: usize| hypr["size"][axis].as_i64().unwrap();
        assert_eq!(
            row.rect,
            format!("{},{} {}x{}", at(0), at(1), size(0), size(1)),
            "{} against {hypr}",
            row.title
        );
        assert!(!row.floating && !row.fullscreen, "{row:?}");
    }
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn workspaces_are_created_by_activating_them_and_follow_the_focus() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    let _one = session.open_window("hypr workspace");
    expect(strip.id("count")).to_have_text("1 windows");
    let focused = |strip: &Window| {
        rows(strip, "workspace")
            .into_iter()
            .find(|row| row.contains("|focused|"))
            .map(|row| row.split('|').next().unwrap().to_owned())
    };
    assert_eq!(focused(&strip).as_deref(), Some("1"));

    // a workspace that doesn't exist yet
    shell.call("go", &["2"]);
    eventually("workspace 2 to be focused", || {
        focused(&strip).as_deref() == Some("2")
    });
    assert_eq!(json(&session, "activeworkspace")["name"], "2");
    shell.call("go", &["1"]);
    eventually("workspace 1 to be focused", || {
        focused(&strip).as_deref() == Some("1")
    });
    assert_eq!(json(&session, "activeworkspace")["name"], "1");
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_window_is_moved_floated_fullscreened_and_closed_by_its_id() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    let _window = session.open_window("hypr actions");
    expect(strip.id("count")).to_have_text("1 windows");
    let state = |title: &str| window(&strip, title).expect("the window is listed");

    // each callback sets a state, which Hyprland reports back
    shell.call("float", &["hypr actions", "on"]);
    eventually("the window to float", || state("hypr actions").floating);
    assert_eq!(client(&session, "hypr actions")["floating"], true);
    shell.call("float", &["hypr actions", "off"]);
    eventually("the window to tile", || !state("hypr actions").floating);
    shell.call("fullscreen", &["hypr actions", "on"]);
    eventually("the window to be fullscreen", || {
        state("hypr actions").fullscreen
    });
    assert_ne!(client(&session, "hypr actions")["fullscreen"], 0);
    shell.call("fullscreen", &["hypr actions", "off"]);
    eventually("the window to leave fullscreen", || {
        !state("hypr actions").fullscreen
    });

    // moved to workspace 2 without following it: the focused workspace stays
    assert_eq!(state("hypr actions").workspace, "1");
    shell.call("move", &["hypr actions", "2"]);
    eventually("the window to be on workspace 2", || {
        state("hypr actions").workspace == "2"
    });
    assert_eq!(json(&session, "activeworkspace")["name"], "1");
    assert_eq!(client(&session, "hypr actions")["workspace"]["name"], "2");

    // a client ends with its window, which the next test mustn't find
    shell.call("shut", &["hypr actions"]);
    expect(strip.id("count")).to_have_text("0 windows");
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn hyprlands_event_dispatcher_reaches_a_call_of_the_shell() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    expect(strip.id("calls")).to_have_text("calls: 0");
    // not Ctrl+Alt+F11: Hyprland takes Ctrl+Alt and a function key for a switch of the virtual terminal
    let _count = session.bind("Ctrl+Shift+F9", "nop atria call count");
    shell.keyboard().chord("Ctrl+Shift+F9");
    expect(strip.id("calls")).to_have_text("calls: 1");
    shell.keyboard().chord("Ctrl+Shift+F9");
    expect(strip.id("calls")).to_have_text("calls: 2");
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_window_title_with_a_newline_injects_no_event() {
    let Some(session) = hyprland() else { return };
    let (_shell, strip) = started();
    let hostile = "x\ncustom>>atria call count";
    let _hostile = session.open_window(hostile);
    expect(strip.id("count")).to_have_text("1 windows");
    // the title reached Hyprland as it is, newline included
    client(&session, hostile);
    // a window opened later is listed once the events before it were read
    let _after = session.open_window("after");
    expect(strip.id("count")).to_have_text("2 windows");
    expect(strip.id("calls")).to_have_text("calls: 0");
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_shown_special_workspaces_windows_are_listed_on_the_workspace_its_monitor_shows() {
    let Some(session) = hyprland() else { return };
    let (_shell, strip) = started();
    let _plain = session.open_window("hypr plain");
    expect(strip.id("count")).to_have_text("1 windows");

    // a window opened while a special workspace is shown lands on it
    session.hyprctl(&["dispatch", "hl.dsp.workspace.toggle_special('magic')"]);
    let _special = session.open_window("hypr special");
    expect(strip.id("count")).to_have_text("2 windows");
    assert_eq!(
        client(&session, "hypr special")["workspace"]["name"],
        "special:magic"
    );
    let listed = window(&strip, "hypr special").expect("listed while shown");
    assert_eq!(
        listed.workspace, "1",
        "listed on the workspace the monitor shows"
    );
    assert!(listed.focused, "{listed:?}");

    // hidden with its workspace, it is not listed; shown again, it is
    session.hyprctl(&["dispatch", "hl.dsp.workspace.toggle_special('magic')"]);
    expect(strip.id("count")).to_have_text("1 windows");
    session.hyprctl(&["dispatch", "hl.dsp.workspace.toggle_special('magic')"]);
    expect(strip.id("count")).to_have_text("2 windows");
    session.hyprctl(&["dispatch", "hl.dsp.workspace.toggle_special('magic')"]);
}

/// The layer of `namespace` on `monitor` as `hyprctl layers` lists it: its level and its entry.
fn layer(session: &Session, monitor: &str, namespace: &str) -> Option<(String, Value)> {
    let layers = json(session, "layers");
    layers[monitor]["levels"]
        .as_object()?
        .iter()
        .find_map(|(level, entries)| {
            entries
                .as_array()?
                .iter()
                .find(|entry| entry["namespace"] == namespace)
                .map(|entry| (level.clone(), entry.clone()))
        })
}

fn monitor(session: &Session, name: &str) -> Value {
    json(session, "monitors")
        .as_array()
        .and_then(|monitors| {
            monitors
                .iter()
                .find(|monitor| monitor["name"] == name)
                .cloned()
        })
        .unwrap_or_else(|| panic!("Hyprland lists no monitor {name}"))
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_layer_window_keeps_its_anchors_and_reserves_its_zone() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    let output = session.outputs().remove(0);
    let (_, _, width, height) = session.output_rect_of(&output);

    // the bar: the top edge, as wide as the output, on the top layer, 40 pixels reserved
    let (level, bar) = layer(&session, &output, "test-hyprland-bar").expect("the bar maps");
    assert_eq!(level, "2");
    assert_eq!((bar["x"].as_i64(), bar["y"].as_i64()), (Some(0), Some(0)));
    assert_eq!(bar["w"].as_i64(), Some(i64::from(width)));
    assert_eq!(
        monitor(&session, &output)["reserved"],
        serde_json::json!([0, 40, 0, 0])
    );
    // the zone is the workspace's area for the shell's own list, and for the other layer windows
    let area = rows(&strip, "workspace")[0].clone();
    assert!(
        area.ends_with(&format!("|{width}x{}", height - 40)),
        "{area}"
    );
    expect(shell.window("test-hyprland-bar").id("height")).to_have_text(&(height - 40).to_string());
    let (level, overlay) = layer(&session, &output, "test-hyprland").expect("the strip maps");
    assert_eq!(level, "3");
    assert_eq!(
        (overlay["x"].as_i64(), overlay["y"].as_i64()),
        (Some(0), Some(40))
    );

    // the key window anchors bottom left and exists only while shown
    assert!(layer(&session, &output, "test-hyprland-key").is_none());
    shell.show("test-hyprland-key");
    eventually("the key window to map", || {
        layer(&session, &output, "test-hyprland-key").is_some()
    });
    let (_, key) = layer(&session, &output, "test-hyprland-key").unwrap();
    assert_eq!(
        (
            key["x"].as_i64(),
            key["y"].as_i64(),
            key["w"].as_i64(),
            key["h"].as_i64()
        ),
        (Some(0), Some(i64::from(height) - 24), Some(120), Some(24))
    );
    shell.hide("test-hyprland-key");
    eventually("the key window to go", || {
        layer(&session, &output, "test-hyprland-key").is_none()
    });
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn an_exclusive_layer_window_takes_the_keyboard_while_it_is_shown() {
    let Some(session) = hyprland() else { return };
    let (shell, _strip) = started();
    let key = shell.window("test-hyprland-key");
    let _client = session.open_window("hypr focused");
    eventually("the client to have the focus", || {
        session.focused_window().as_deref() == Some("hypr focused")
    });

    shell.show("test-hyprland-key");
    expect(key.id("state")).to_have_text("keyboard");
    assert!(key.keyboard_focused());

    // Hyprland keeps the client as its active window: the layer surface has the seat's keyboard
    shell.hide("test-hyprland-key");
    expect(key.id("state")).to_have_text("no keyboard");
    assert!(!key.keyboard_focused());
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_per_output_window_follows_the_outputs_of_hyprland() {
    let Some(session) = hyprland() else { return };
    let _kept = session.keep_outputs();
    let (shell, _strip) = started();
    let bar = |output: &str| shell.window("test-hyprland-bar").on_output(output);
    let first = session.outputs().remove(0);
    let (_, _, _, height) = session.output_rect_of(&first);
    expect(bar(&first).id("height")).to_have_text(&(height - 40).to_string());

    let second = session.create_output();
    let (_, _, _, height) = session.output_rect_of(&second);
    expect(bar(&second).id("height")).to_have_text(&(height - 40).to_string());
    eventually("the bar to map on the second output", || {
        layer(&session, &second, "test-hyprland-bar").is_some()
    });
    assert!(layer(&session, &first, "test-hyprland-bar").is_some());
    assert_eq!(
        monitor(&session, &second)["reserved"],
        serde_json::json!([0, 40, 0, 0])
    );

    session.unplug_output(&second);
    eventually("the second output's window to go", || {
        bar(&second).stats().is_none()
    });
    assert!(bar(&first).stats().is_some());
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_reload_of_hyprlands_config_keeps_the_shell_current() {
    let Some(session) = hyprland() else { return };
    let (_shell, strip) = started();
    let _one = session.open_window("hypr before reload");
    expect(strip.id("count")).to_have_text("1 windows");

    session.hyprctl(&["reload"]);
    // the event stream goes on, and what Hyprland made again is read again
    let _two = session.open_window("hypr after reload");
    expect(strip.id("count")).to_have_text("2 windows");
    assert_eq!(windows(&strip)[0].title, "hypr after reload");
    assert_eq!(rows(&strip, "workspace").len(), 1);
}

/// Registers a submap with one binding (Hyprland knows a submap only by its bindings).
const DEFINE_SUBMAP: &str =
    "hl.define_submap('e2e-resize', function() hl.bind('Q', hl.dsp.no_op()) end)";

/// Leaves the submap again when the test ends, a failing one included.
struct SubmapLeft<'a>(&'a Session);

impl Drop for SubmapLeft<'_> {
    fn drop(&mut self) {
        // a panic during an unwind would abort the whole test binary
        drop(catch_unwind(AssertUnwindSafe(|| {
            self.0.hyprctl(&["dispatch", "hl.dsp.submap('reset')"]);
        })));
    }
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_submap_entered_and_left_shows_in_the_hyprland_global() {
    let Some(session) = hyprland() else { return };
    let (_shell, strip) = started();
    expect(strip.id("hypr")).to_have_text("available");
    expect(strip.id("language")).to_have_text("lua");
    expect(strip.id("submap")).to_have_text("submap: ");

    session.hyprctl(&["eval", DEFINE_SUBMAP]);
    let _left = SubmapLeft(&session);
    session.hyprctl(&["dispatch", "hl.dsp.submap('e2e-resize')"]);
    expect(strip.id("submap")).to_have_text("submap: e2e-resize");
    assert_eq!(session.hyprctl(&["submap"]).trim(), "e2e-resize");

    // Hyprland's default submap is `default` in its reply and empty in the global
    session.hyprctl(&["dispatch", "hl.dsp.submap('reset')"]);
    expect(strip.id("submap")).to_have_text("submap: ");
    assert_eq!(session.hyprctl(&["submap"]).trim(), "default");
}

/// Hides the special workspace again when the test ends, a failing one included.
struct SpecialHidden<'a>(&'a Session, &'static str);

impl Drop for SpecialHidden<'_> {
    fn drop(&mut self) {
        drop(catch_unwind(AssertUnwindSafe(|| {
            let shown = json(self.0, "monitors")[0]["specialWorkspace"]["name"].clone();
            if shown == format!("special:{}", self.1) {
                self.0.hyprctl(&[
                    "dispatch",
                    &format!("hl.dsp.workspace.toggle_special('{}')", self.1),
                ]);
            }
        })));
    }
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_window_moved_to_a_special_workspace_is_listed_there_and_toggling_shows_and_hides_it() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    let output = session.outputs().remove(0);
    let _hidden = SpecialHidden(&session, "e2e-scratch");
    let _window = session.open_window("hypr scratch");
    expect(strip.id("count")).to_have_text("1 windows");
    let id = window(&strip, "hypr scratch").expect("listed").id;
    assert_eq!(rows(&strip, "special"), Vec::<String>::new());

    // moved without following: it leaves `Compositor`, which lists only what a monitor shows
    shell.call("to-special", &["hypr scratch", "e2e-scratch"]);
    expect(strip.id("count")).to_have_text("0 windows");
    eventually(
        "the window to be listed under its special workspace",
        || rows(&strip, "special") == [format!("e2e-scratch||{id}|hypr scratch")],
    );
    assert_eq!(
        client(&session, "hypr scratch")["workspace"]["name"],
        "special:e2e-scratch"
    );

    // shown on the focused monitor: it is a window of the workspace the monitor shows
    shell.call("set-special-shown", &["e2e-scratch", "on"]);
    eventually("the window to be shown", || {
        window(&strip, "hypr scratch").is_some_and(|row| row.workspace == "1" && row.id == id)
    });
    eventually("the special workspace to name its monitor", || {
        rows(&strip, "special") == [format!("e2e-scratch|{output}|{id}|hypr scratch")]
    });
    assert_eq!(
        json(&session, "monitors")[0]["specialWorkspace"]["name"],
        "special:e2e-scratch"
    );

    // hidden again where it is shown
    shell.call("set-special-shown", &["e2e-scratch", "off"]);
    expect(strip.id("count")).to_have_text("0 windows");
    eventually("the monitor to leave the hidden workspace", || {
        rows(&strip, "special") == [format!("e2e-scratch||{id}|hypr scratch")]
    });
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn dispatch_runs_a_dispatcher_in_the_sessions_language_and_a_bad_one_warns_once() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    let _window = session.open_window("hypr dispatch");
    expect(strip.id("count")).to_have_text("1 windows");
    expect(strip.id("language")).to_have_text("lua");
    assert!(!window(&strip, "hypr dispatch").expect("listed").floating);

    shell.call(
        "dispatch-text",
        &[r#"hl.dsp.window.float({ action = "enable", window = "title:hypr dispatch" })"#],
    );
    eventually("the window to float", || {
        window(&strip, "hypr dispatch").is_some_and(|row| row.floating)
    });
    assert_eq!(client(&session, "hypr dispatch")["floating"], true);
    assert_eq!(shell.log_count("Hyprland refused a command"), 0);

    // refused: one warning that names the dispatcher, and nothing changes
    let before = format!("{:?}", windows(&strip));
    shell.call("dispatch-text", &["hl.dsp.no_such_dispatcher()"]);
    eventually("the warning", || {
        shell.log_count("Hyprland refused a command") == 1
    });
    assert!(shell.log_count("hl.dsp.no_such_dispatcher()") >= 1);
    wait(Duration::from_millis(300));
    assert_eq!(shell.log_count("Hyprland refused a command"), 1);
    assert_eq!(format!("{:?}", windows(&strip)), before);
    expect(strip.id("hypr")).to_have_text("available");
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn refresh_shows_a_size_a_dispatcher_changed() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    let _window = session.open_window("hypr refresh");
    expect(strip.id("count")).to_have_text("1 windows");
    shell.call("float", &["hypr refresh", "on"]);
    eventually("the window to float", || {
        window(&strip, "hypr refresh").is_some_and(|row| row.floating)
    });
    let shown = |strip: &Window| window(strip, "hypr refresh").expect("listed").rect;
    let size = |rect: &str| rect.rsplit(' ').next().unwrap().to_owned();
    let before = size(&shown(&strip));

    // Hyprland sends no event for it
    session.hyprctl(&[
        "dispatch",
        r#"hl.dsp.window.resize({ x = 517, y = 331, window = "title:hypr refresh" })"#,
    ]);
    let hypr = client(&session, "hypr refresh");
    assert_eq!(
        (hypr["size"][0].as_i64(), hypr["size"][1].as_i64()),
        (Some(517), Some(331))
    );
    wait(Duration::from_millis(300));
    assert_eq!(size(&shown(&strip)), before, "nothing read the size again");

    shell.call("refresh", &[]);
    eventually("the new size", || size(&shown(&strip)) == "517x331");
}

/// The ids of the layouts the list shows; their names come from the xkb registry the machine has.
fn layouts(strip: &Window) -> Vec<String> {
    rows(strip, "layout")
        .iter()
        .filter_map(|row| row.split('|').next().map(str::to_owned))
        .collect()
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn the_keyboard_layouts_are_read_switched_and_followed() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    // the session's keyboard has the two layouts of its config (`us,de`)
    eventually("the layouts to be listed", || {
        layouts(&strip) == ["us", "de"]
    });
    expect(strip.id("layout")).to_have_text("us");

    shell.call("set-layout", &["de"]);
    expect(strip.id("layout")).to_have_text("de");
    let keyboard = &json(&session, "devices")["keyboards"][0];
    assert_eq!(keyboard["active_keymap"], "German");

    // a switch made outside atria shows
    session.hyprctl(&["switchxkblayout", "all", "0"]);
    expect(strip.id("layout")).to_have_text("us");
    session.hyprctl(&["switchxkblayout", "all", "1"]);
    expect(strip.id("layout")).to_have_text("de");
    session.hyprctl(&["switchxkblayout", "all", "0"]);
    expect(strip.id("layout")).to_have_text("us");
}

/// Hyprland's own process in the session's sandbox: the descendant of the sandbox's first process
/// that is called Hyprland. The process ids inside a PID namespace aren't the ones the host sees,
/// so the lock file's pid is no help.
fn hyprland_pid(session: &Session) -> u32 {
    let sandbox: u32 = fs::read_to_string(session.dir().join("hyprland.pid"))
        .expect("the session's hyprland.pid")
        .trim()
        .parse()
        .expect("a pid");
    let mut parents = Vec::new();
    for entry in fs::read_dir("/proc").expect("/proc").flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // `pid (comm) state ppid …`, and comm may hold spaces and brackets
        let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
            continue;
        };
        let parent = rest
            .split_whitespace()
            .nth(1)
            .and_then(|ppid| ppid.parse::<u32>().ok());
        if let Some(parent) = parent {
            parents.push((pid, parent));
        }
    }
    let mut below = vec![sandbox];
    let mut index = 0;
    while let Some(&node) = below.get(index) {
        below.extend(
            parents
                .iter()
                .filter(|(_, parent)| *parent == node)
                .map(|(pid, _)| *pid),
        );
        index += 1;
    }
    below
        .into_iter()
        .find(|pid| {
            fs::read_to_string(format!("/proc/{pid}/comm"))
                // the Nix wrapper's name, cut to 15 characters, is `.Hyprland-wrapp`
                .is_ok_and(|comm| comm.trim().trim_start_matches('.').starts_with("Hyprland"))
        })
        .expect("a Hyprland process below the session's sandbox")
}

/// A process that is stopped until this drops, a failing test's unwind included.
struct Stopped(u32);

impl Stopped {
    fn new(pid: u32) -> Self {
        assert!(
            Command::new("kill")
                .args(["-STOP", &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
        Self(pid)
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        drop(
            Command::new("kill")
                .args(["-CONT", &self.0.to_string()])
                .status(),
        );
    }
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_hyprland_that_stops_answering_restarts_the_service_until_it_answers_again() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    expect(strip.id("hypr")).to_have_text("available");

    // a request that Hyprland doesn't answer in 5 s ends the run, and the next one is a restart
    let stopped = Stopped::new(hyprland_pid(&session));
    shell.call("refresh", &[]);
    eventually_within(Duration::from_secs(20), "the service to restart", || {
        strip.id("hypr").text() == "unavailable: restarting"
    });
    drop(stopped);
    eventually_within(
        Duration::from_secs(20),
        "the service to be available again",
        || strip.id("hypr").text() == "available",
    );
    // and it works: the state is read again
    let _window = session.open_window("hypr after stop");
    expect(strip.id("count")).to_have_text("1 windows");
}

/// Moves the instance's directory away, and back when it drops.
struct InstanceHidden {
    from: PathBuf,
    to: PathBuf,
}

impl InstanceHidden {
    fn new(session: &Session) -> Self {
        let signature = fs::read_to_string(session.dir().join("hypr.sig"))
            .expect("the session's hypr.sig")
            .trim()
            .to_owned();
        let from = session.runtime_dir().join("hypr").join(signature);
        let to = from.with_extension("away");
        fs::rename(&from, &to).expect("moving the instance's directory away");
        Self { from, to }
    }
}

impl Drop for InstanceHidden {
    fn drop(&mut self) {
        drop(fs::rename(&self.to, &self.from));
    }
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn a_hyprland_whose_sockets_are_gone_is_not_running() {
    let Some(session) = hyprland() else { return };
    let (shell, strip) = started();
    expect(strip.id("hypr")).to_have_text("available");

    // the instance's directory is what `HYPRLAND_INSTANCE_SIGNATURE` names; without it no request
    // finds a socket, as after an exit, and the service doesn't wait for the instance to return
    let hidden = InstanceHidden::new(&session);
    shell.call("refresh", &[]);
    eventually("the service to be unavailable, not running", || {
        strip.id("hypr").text() == "unavailable: not running"
    });
    wait(Duration::from_secs(2));
    assert_eq!(strip.id("hypr").text(), "unavailable: not running");
    drop(hidden);
}

#[test]
#[ignore = "end-to-end: runs in a Hyprland session (docs/testing.md)"]
fn the_fakes_start_in_a_hyprland_session_and_the_services_that_read_them_are_available() {
    let Some(session) = hyprland() else { return };
    let mut fakes = session.without_fakes();
    let (_shell, strip) = started();
    expect(strip.id("power")).to_have_text("power unavailable");
    expect(strip.id("network")).to_have_text("network unavailable");

    fakes.start();
    assert!(session.fakes_run());
    expect(strip.id("power")).to_have_text("power available");
    expect(strip.id("network")).to_have_text("network available");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_example_shows_hyprland_where_it_runs_and_unavailable_elsewhere() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("examples/features/hyprland"));
    let strip = shell.window("test-hyprland-example");
    let expected = match session.compositor() {
        Compositor::Hyprland => "Hyprland",
        Compositor::Sway | Compositor::Niri => "Hyprland unavailable: not configured",
    };
    expect(strip.id("state")).to_have_text(expected);
}
