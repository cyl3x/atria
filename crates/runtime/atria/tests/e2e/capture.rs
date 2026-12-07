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

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn every_output_is_frozen_at_once_by_a_still_of_its_own_name() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let shell = Shell::start(
        SHELL,
        repo("crates/runtime/atria/tests/e2e/capture-outputs"),
    );
    let panel = shell.window("test-capture-outputs");
    shell.wait_until_available("Capture");
    for output in [&first, &second] {
        let width = panel.clone().on_output(output).id("still width");
        eventually("the output's still", || {
            width.text().parse::<u32>().is_ok_and(|pixels| pixels > 0)
        });
    }
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn each_capture_ends_its_own_attempt() {
    let session = Session::require();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/capture-still"));
    let panel = shell.window("test-capture-still");
    panel.wait_until_listed();
    shell.wait_until_available("Capture");
    let _ = &session;
    let attempt = panel.id("capture attempt");

    // the first capture ends done while the second, the latest call's, waits for its source
    panel.role("button").with_label("capture pair").click();
    let first = panel.id("still a");
    eventually("the first capture's still", || {
        first.text().parse::<u32>().is_ok_and(|pixels| pixels > 0)
    });
    assert_eq!(
        attempt.text(),
        "busy",
        "the first capture's end is not the latest call's"
    );
    eventually("the second capture's own end", || {
        attempt.text().starts_with("failed")
    });

    // a capture replaced while it waits ends failed on no attempt but its own, which isn't current
    panel.role("button").with_label("capture replace").click();
    let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < until {
        assert_eq!(
            attempt.text(),
            "busy",
            "the replaced capture's end is not the latest call's"
        );
    }
    eventually("the replacing capture's own end", || {
        attempt.text().starts_with("failed")
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_sample_at_scale_one_and_a_half_is_the_pixels_around_the_pointer() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let output = session.outputs().remove(0);
    session.swaymsg(&["output", &output, "scale", "1.5"]);
    eventually("the output at scale 1.5", || {
        (session.output_scale() - 1.5).abs() < 0.01
    });
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/capture-sample"));
    let panel = shell.window("test-capture-sample");
    shell.wait_until_available("Capture");
    expect(&panel).to_be_shown();
    let (left, top, ..) = session.output_rect_of(&output);

    // the boundary of the two colours is at physical x 600; the point is on the first blue pixel
    shell.pointer().move_to(left + 400, top + 200);
    expect(panel.id("hex")).to_have_text("#0000ff");
    expect(panel.id("side")).to_have_text("11");

    // the magnifier at (30, 30) physical: five red columns, then six blue ones
    eventually("the magnifier's picture", || {
        let at = |x, y| session.pixel(&output, x, y);
        at(30, 30) == [255, 0, 0]
            && at(34, 40) == [255, 0, 0]
            && at(35, 40) == [0, 0, 255]
            && at(40, 40) == [0, 0, 255]
            && at(41, 40) != [0, 0, 255]
    });

    // a move to the red side follows
    shell.pointer().move_to(left + 100, top + 200);
    expect(panel.id("hex")).to_have_text("#ff0000");
}
