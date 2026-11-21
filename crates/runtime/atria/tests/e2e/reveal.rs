//! `LayerWindow.reveal-edge` (`examples/features/reveal-edge`): a hidden window shows when the
//! pointer reaches the strip along its edge, and the strip exists only while it is hidden
//! (docs/testing.md, "End-to-end tests").

use atria_e2e::{Session, Shell, Window, eventually, expect, repo};

use super::SHELL;

const PANEL: &str = "test-reveal-panel";

fn start() -> Shell {
    Shell::start(SHELL, repo("examples/features/reveal-edge"))
}

/// Whether the window has a strip along its edge now.
fn has_strip(window: &Window) -> bool {
    window.stats().is_some_and(|stats| stats.reveal_strip)
}

/// The pointer on the last pixel row of `output`, in the middle.
fn move_to_bottom_edge(session: &Session, shell: &Shell, output: &str) {
    let (left, top, width, height) = session.output_rect_of(output);
    shell.pointer().move_to(left + width / 2, top + height - 1);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_pointer_at_the_bottom_edge_shows_a_hidden_window_and_leaving_hides_it_with_its_strip_back() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = start();
    let panel = shell.window(PANEL).on_output(&output);
    panel.wait_until_listed();
    expect(&panel).to_be_hidden();
    assert!(has_strip(&panel), "a hidden window has its strip");

    move_to_bottom_edge(&session, &shell, &output);
    expect(&panel).to_be_shown();
    expect(panel.id("message")).to_be_visible();
    assert!(!has_strip(&panel), "a shown window has none");

    // sway sends no enter to a window that maps under a parked pointer: the first move inside it
    // does, and only a pointer that has entered can leave
    let (left, top, width, height) = session.output_rect_of(&output);
    shell.pointer().move_to(left + width / 2, top + height - 10);
    eventually("the pointer to be over the panel", || {
        panel.stats().is_some_and(|stats| stats.pointer.is_some())
    });

    // away from the panel it hides itself, and the strip returns
    shell.pointer().move_to(left + width / 2, top + height / 2);
    expect(&panel).to_be_hidden();
    eventually("the strip to come back", || has_strip(&panel));

    // and the edge shows it again
    move_to_bottom_edge(&session, &shell, &output);
    expect(&panel).to_be_shown();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_per_output_window_has_a_strip_on_every_output_and_an_edge_shows_it_on_its_output_only() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let shell = start();
    let on_first = shell.window(PANEL).on_output(&first);
    let on_second = shell.window(PANEL).on_output(&second);
    on_second.wait_until_listed();
    expect(&on_first).to_be_hidden();
    expect(&on_second).to_be_hidden();
    assert!(has_strip(&on_first) && has_strip(&on_second));

    // the second output's edge shows the window there; the first output keeps its strip
    move_to_bottom_edge(&session, &shell, &second);
    expect(&on_second).to_be_shown();
    expect(&on_first).to_be_hidden();
    assert!(!has_strip(&on_second) && has_strip(&on_first));
    expect(on_second.id("message")).to_be_visible();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_is_hidden_again_by_the_config_gets_its_strip_after_the_linger() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = start();
    let panel = shell.window(PANEL).on_output(&output);
    panel.wait_until_listed();

    shell.show(PANEL);
    expect(&panel).to_be_shown();
    assert!(!has_strip(&panel));
    shell.hide(PANEL);
    // lingering, it is still mapped and has no strip
    expect(&panel).to_be_hidden();
    eventually("the strip after the hide", || has_strip(&panel));
}
