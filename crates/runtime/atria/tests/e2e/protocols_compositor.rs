//! `Compositor` served by the protocols service: sway runs, but the shell has no `$SWAYSOCK`, as on
//! a compositor with no IPC backend.

use std::collections::BTreeSet;

use atria_e2e::{Session, Shell, eventually, expect, repo};

use super::SHELL;

fn start() -> Shell {
    Shell::builder(SHELL, repo("examples/features/compositor"))
        .env("SWAYSOCK", "")
        .start()
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_protocols_list_the_windows_and_the_workspaces_and_act_on_them() {
    let session = Session::require();
    let shell = start();
    let strip = shell.window("test-compositor");
    shell.wait_until_available("Compositor");
    expect(strip.id("count")).to_have_text("0 windows");

    let _one = session.open_window("protocols one");
    expect(strip.id("count")).to_have_text("1 windows");
    let _two = session.open_window("protocols two");
    expect(strip.id("count")).to_have_text("2 windows");
    // the one opened last has the focus, so it is first; no protocol says its workspace
    expect(strip.id("window-title-0")).to_have_text("protocols two");
    expect(strip.id("window-focused-0")).to_have_text("focused");
    expect(strip.id("window-workspace-0")).to_have_text("");

    // the ids are the ones `Toplevels` has
    let ids = |prefix: &str| -> BTreeSet<String> {
        (0..2)
            .map(|index| strip.id(&format!("{prefix}-{index}")).text())
            .collect()
    };
    expect(strip.id("toplevel-id-1")).to_be_visible();
    assert_eq!(ids("window-id"), ids("toplevel-id"));

    // a click on the other window focuses it
    strip.id("focus-1").click();
    expect(strip.id("window-title-0")).to_have_text("protocols one");
    expect(strip.id("window-focused-0")).to_have_text("focused");

    // the active workspace of the focused window's output is the focused one: with the empty
    // workspace shown no window has the focus, so none is; switching back focuses the window again
    eventually("a focused workspace", || {
        strip.id("focused-workspace").text() != "none"
    });
    let first = strip.id("focused-workspace").text();
    session.swaymsg(&["workspace", "2"]);
    expect(strip.id("focused-workspace")).to_have_text("none");
    strip.id(&format!("workspace-{first}")).click();
    expect(strip.id("focused-workspace")).to_have_text(&first);

    // close asks the focused window to close, and only it
    strip.id("close-0").click();
    expect(strip.id("count")).to_have_text("1 windows");
    expect(strip.id("window-title-0")).to_have_text("protocols two");
}
