//! The end-to-end shell's overview and the dock's pin menu and applications button, against the
//! fakes (docs/testing.md, "End-to-end tests"). The menu's rows take the default action, since a
//! popup's elements can't be placed by the pointer.

use atria_e2e::{Button, Session, Shell, eventually, expect, repo};

use super::{SHELL, applications, example_shell_with, marker, start_in};

const OVERVIEW: &str = "atria-overview";

/// The menu's pin row (`Lists.with`) keeps an application in the dock after its window closes, and
/// the unpin row (`Lists.without`) takes it out again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_dock_menu_pins_a_running_application_and_unpins_it() {
    let session = Session::require();
    let config = example_shell_with("[dock]\npinned = []\nautohide = false\n");
    let shell = Shell::start(SHELL, config.path());
    let dock = shell.window("atria-dock");
    dock.wait_until_listed();

    let client = session.open_window_as("e2e-dock-pin", "pin me");
    let item = dock.id("dock-e2e-dock-pin");
    eventually("the running application in the dock", || item.count() == 1);
    item.click_with(Button::Right);
    expect(dock.id("dock-pin-e2e-dock-pin")).to_be_visible();
    assert_eq!(dock.id("dock-unpin-e2e-dock-pin").count(), 0);
    dock.id("dock-pin-e2e-dock-pin").activate();

    // pinned, it stays when its window is gone
    drop(client);
    eventually("the window to go", || {
        session.sway_window("e2e-dock-pin").is_none()
    });
    eventually("no windows counted", || item.element().value == "0");
    assert_eq!(item.count(), 1, "the pinned application left the dock");

    item.click_with(Button::Right);
    expect(dock.id("dock-unpin-e2e-dock-pin")).to_be_visible();
    dock.id("dock-unpin-e2e-dock-pin").activate();
    eventually("the unpinned application to leave the dock", || {
        item.count() == 0
    });
}

/// The dock's applications button opens the picker, whose rows launch.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_docks_applications_button_opens_the_picker_and_a_click_launches() {
    let data = applications(&[("e2e-dock-grid.desktop", "Grid Guest")]);
    let config = example_shell_with("[dock]\npinned = []\nautohide = false\n");
    let shell = start_in(config.path(), &data);
    let dock = shell.window("atria-dock");
    let picker = shell.window("atria-applications");
    dock.wait_until_listed();

    dock.id("dock-show-apps").click();
    expect(&picker).to_be_shown();
    expect(picker.id("application-e2e-dock-grid.desktop")).to_have_text("Grid Guest");
    picker.id("application-e2e-dock-grid.desktop").click();
    eventually("the launched application to leave its marker", || {
        marker(&data, "e2e-dock-grid.desktop").exists()
    });
    expect(&picker).to_be_hidden();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_overview_opens_by_its_binding_filters_launches_and_escape_closes() {
    let data = applications(&[
        ("e2e-overview-marker.desktop", "Marker Maker"),
        ("e2e-overview-decoy.desktop", "Decoy Dancer"),
    ]);
    let shell = start_in(&repo("tests/e2e-shell"), &data);
    let overview = shell.window(OVERVIEW);
    overview.wait_until_listed();
    assert_eq!(
        overview.stats().map(|window| window.shown),
        Some(false),
        "the overview starts hidden"
    );

    // the line of a sway binding `bindsym --release Super_L nop atria call toggle-overview`
    shell.call("toggle-overview", &[]);
    expect(&overview).to_be_shown();
    expect(&overview).to_have_keyboard();
    shell.keyboard().type_text("marker");
    expect(overview.id("result/e2e-overview-marker.desktop")).to_have_text("Marker Maker");
    expect(overview.id("result/e2e-overview-decoy.desktop")).to_have_count(0);
    shell.keyboard().key("Return");
    eventually("the launched application to leave its marker", || {
        marker(&data, "e2e-overview-marker.desktop").exists()
    });
    expect(&overview).to_be_hidden();

    // it opens again with an empty field, Escape closes it, and the binding toggles it
    shell.call("toggle-overview", &[]);
    expect(&overview).to_be_shown();
    expect(overview.id("search")).to_have_text("");
    expect(&overview).to_have_keyboard();
    shell.keyboard().key("Escape");
    expect(&overview).to_be_hidden();
    shell.call("toggle-overview", &[]);
    expect(&overview).to_be_shown();
    shell.call("toggle-overview", &[]);
    expect(&overview).to_be_hidden();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_click_on_a_window_in_the_overview_focuses_it_and_closes_the_overview() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let overview = shell.window(OVERVIEW);
    overview.wait_until_listed();

    let _first = session.open_window_as("e2e-overview-ws", "alpha");
    session.swaymsg(&["workspace", "e2e-two"]);
    let _second = session.open_window_as("e2e-overview-ws", "beta");
    eventually("the second window to have the focus", || {
        session.focused_window().as_deref() == Some("beta")
    });

    shell.call("toggle-overview", &[]);
    expect(&overview).to_be_shown();
    // the windows of both workspaces are there, each as a box
    expect(overview.role("button").with_label("alpha")).to_have_count(1);
    expect(overview.role("button").with_label("beta")).to_have_count(1);
    overview.role("button").with_label("alpha").click();
    expect(&overview).to_be_hidden();
    eventually("the clicked window to have the focus", || {
        session.focused_window().as_deref() == Some("alpha")
    });
    // the click went back to the first workspace; `e2e-two` goes with its window, so the next test starts where this one did
}
