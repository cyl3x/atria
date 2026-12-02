//! A window's preview and still need no other global to be read.

use atria_e2e::{Session, Shell, eventually, expect, repo};

use super::SHELL;

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_windows_preview_works_without_a_read_of_the_capture_windows() {
    let session = Session::require();
    let shell = Shell::start(
        SHELL,
        repo("crates/runtime/atria/tests/e2e/capture-windows"),
    );
    let panel = shell.window("test-capture-windows");
    panel.wait_until_listed();
    shell.wait_until_available("Capture");
    let _window = session.open_window("capture target");
    let width = panel.id("preview-capture target");
    expect(width.clone()).to_be_visible();
    eventually("the window's picture", || {
        width.text().parse::<u32>().is_ok_and(|pixels| pixels > 0)
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_still_of_a_window_works_without_a_read_of_the_capture_windows() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/capture-still"));
    let panel = shell.window("test-capture-still");
    panel.wait_until_listed();
    shell.wait_until_available("Capture");
    let _window = session.open_window("capture target");
    expect(panel.id("count")).to_have_text("1 windows");
    let button = panel.role("button").with_label("capture capture target");
    expect(button.clone()).to_be_visible();
    button.click();
    expect(panel.id("capture attempt")).to_have_text("done");
}
