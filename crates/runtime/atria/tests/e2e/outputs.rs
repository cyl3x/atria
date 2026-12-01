//! Outputs, scale and hotplug: windows on outputs that come, go and change scale, and the example
//! shell on the layout of the user's own machine (docs/testing.md, "End-to-end tests"). Every test
//! takes `Session::keep_outputs` first, so the session is as it was after it.

use atria_e2e::{Session, Shell, Window, eventually, expect, repo};

use super::SHELL;

/// The colour of the test windows' 2 px border (`outputs/shell.slint`).
const BORDER: [u8; 3] = [0xfb, 0x49, 0x34];

/// Whether a pixel is the border's colour or the border half over the dark behind it, which is
/// what the compositor makes of a buffer that ends in the middle of a physical pixel.
fn bordered(pixel: [u8; 3]) -> bool {
    let [red, green, blue] = pixel;
    red >= 100 && green < 80 && blue < 80
}

fn shell(session: &Session) -> Shell {
    shell_drawing(session, false)
}

fn shell_drawing(session: &Session, gpu: bool) -> Shell {
    assert_eq!(
        session.outputs().len(),
        1,
        "these tests start from one output"
    );
    let builder = Shell::builder(SHELL, repo("crates/runtime/atria/tests/e2e/outputs"));
    if gpu {
        builder.env("ATRIA_RENDERER", "gpu").start()
    } else {
        builder.start()
    }
}

/// Whether the shell lists a window of `namespace` on `output`.
fn listed(shell: &Shell, namespace: &str, output: &str) -> bool {
    shell
        .stats()
        .windows
        .iter()
        .any(|window| window.namespace == namespace && window.output.as_deref() == Some(output))
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_per_output_window_appears_on_a_new_output_and_goes_with_it() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let shell = shell(&session);
    let first = session.outputs().remove(0);
    let per_output = shell.window("test-outputs-per");
    expect(per_output.clone().on_output(&first).id("screen")).to_have_text(&format!("{first} 1"));

    let second = session.create_output();
    // its own window, which knows its own output
    expect(per_output.clone().on_output(&second).id("screen")).to_have_text(&format!("{second} 1"));
    expect(&per_output.clone().on_output(&second)).to_be_shown();
    expect(&per_output.clone().on_output(&first)).to_be_shown();

    session.unplug_output(&second);
    eventually("the unplugged output's window gone", || {
        !listed(&shell, "test-outputs-per", &second)
    });
    expect(&per_output.on_output(&first)).to_be_shown();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn screen_focused_follows_the_output_with_the_focus() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    session.swaymsg(&["focus", "output", &first]);
    let shell = shell_with_two(&session);
    let per_output = shell.window("test-outputs-per");
    expect(per_output.clone().on_output(&first).id("focus")).to_have_text("focused");
    expect(per_output.clone().on_output(&second).id("focus")).to_have_text("not focused");

    session.swaymsg(&["focus", "output", &second]);
    expect(per_output.clone().on_output(&first).id("focus")).to_have_text("not focused");
    expect(per_output.on_output(&second).id("focus")).to_have_text("focused");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_single_window_on_an_unplugged_output_comes_back_and_an_on_request_one_counts_as_hidden() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    // single windows open on the output the compositor has focused
    session.swaymsg(&["focus", "output", &second]);
    let shell = shell_with_two(&session);
    let always = shell.window("test-outputs-always");
    let request = shell.window("test-outputs-request");
    expect(&always).to_be_shown();
    eventually("the always-shown window on the second output", || {
        session.pixel(&second, 0, 0) == BORDER
    });
    assert_ne!(
        session.pixel(&first, 0, 0),
        BORDER,
        "the window is on the first output too"
    );
    expect(&request).to_be_hidden();
    shell.show("test-outputs-request");
    expect(&request).to_be_shown();
    eventually("the on-request window on the second output", || {
        session.pixel(&second, 400, 0) == BORDER
    });

    session.unplug_output(&second);
    // the compositor closed both surfaces: the always-shown window is made again, on the output
    // that is left; the on-request one counts as hidden until it is asked for
    eventually("the always-shown window on the first output", || {
        session.pixel(&first, 0, 0) == BORDER
    });
    expect(&always).to_be_shown();
    expect(&request).to_be_hidden();
    assert_ne!(
        session.pixel(&first, 400, 0),
        BORDER,
        "it came back by itself"
    );
    shell.show("test-outputs-request");
    expect(&request).to_be_shown();
    eventually("the on-request window on the first output", || {
        session.pixel(&first, 400, 0) == BORDER
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_is_not_per_output_reads_the_output_it_is_on() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    session.swaymsg(&["focus", "output", &second]);
    let shell = shell_with_two(&session);
    let always = shell.window("test-outputs-always");
    let normal = shell.window("test-outputs-normal");
    // the compositor put both on the focused output
    expect(always.id("screen")).to_have_text(&format!("{second} 1"));
    expect(normal.id("screen")).to_have_text(&second);

    // a toplevel moves with sway's `move`
    session.swaymsg(&[
        "[app_id=\"test-outputs-normal\"]",
        "move",
        "to",
        "output",
        &first,
    ]);
    expect(normal.id("screen")).to_have_text(&first);

    // a layer surface is made again on the output that is left
    session.unplug_output(&second);
    expect(always.id("screen")).to_have_text(&format!("{first} 1"));
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_shown_again_does_not_read_the_output_it_left() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    session.swaymsg(&["focus", "output", &first]);
    let shell = shell_with_two(&session);
    let request = shell.window("test-outputs-request");

    shell.show("test-outputs-request");
    expect(request.id("screen")).to_have_text(&first);
    shell.hide("test-outputs-request");
    expect(&request).to_be_hidden();

    // the compositor puts it on the output with the focus, which only the surface learns: a
    // handler that runs before it exists sees no output, not the one it left
    session.swaymsg(&["focus", "output", &second]);
    shell.show("test-outputs-request");
    expect(request.id("screen")).to_have_text(&second);
    expect(request.id("at-show")).to_have_text("unknown");
}

fn shell_with_two(session: &Session) -> Shell {
    assert_eq!(
        session.outputs().len(),
        2,
        "this test starts from two outputs"
    );
    Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/outputs"))
}

/// The `scale_milli` of a window once it has drawn a frame after `after`.
fn scale_after(window: &Window, after: Option<u64>) -> Option<u32> {
    let stats = window.stats()?;
    (stats.last_frame_ns > after).then_some(stats.scale_milli)
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_output_change_works_from_a_call_while_no_window_reads_the_outputs() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let shell = shell(&session);
    let output = session.outputs().remove(0);
    // shown, so that the call holds nothing for it, and it reads no `outputs`
    shell.show("test-outputs-keys");
    expect(&shell.window("test-outputs-keys")).to_be_shown();
    shell.call("scale-to", &[&output, "2"]);
    eventually("the output at scale 2", || {
        (session.output_scale() - 2.0).abs() < 0.01
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_scale_change_redraws_the_window_and_clicks_still_land() {
    scale_change(false);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_scale_change_redraws_the_window_and_clicks_still_land_on_the_gpu() {
    scale_change(true);
}

fn scale_change(gpu: bool) {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let shell = shell_drawing(&session, gpu);
    let output = session.outputs().remove(0);
    let always = shell.window("test-outputs-always");
    expect(&always).to_be_shown();
    eventually("the first frame at scale 1", || {
        scale_after(&always, None) == Some(1000)
    });
    let clicks = always.id("clicks");

    let mut seen = always.stats().and_then(|window| window.last_frame_ns);
    session.swaymsg(&["output", &output, "scale", "2"]);
    eventually("a frame at scale 2", || {
        scale_after(&always, seen) == Some(2000)
    });
    seen = always.stats().and_then(|window| window.last_frame_ns);
    always.id("hit").click();
    expect(clicks.clone()).to_have_text("clicks 1");
    // 301x201 at scale 2 is 602x402: the border reaches the last row and the last column
    eventually("the border on the last row and column at scale 2", || {
        session.pixel(&output, 601, 400) == BORDER && session.pixel(&output, 300, 401) == BORDER
    });

    session.swaymsg(&["output", &output, "scale", "1.5"]);
    eventually("a frame at scale 1.5", || {
        scale_after(&always, seen) == Some(1500)
    });
    always.id("hit").click();
    expect(clicks).to_have_text("clicks 2");
    // 301x201 at scale 1.5 is 451.5x301.5, a buffer of 452x302, whose border is 3 pixels wide
    // (2 x 1.5). A buffer a pixel short cuts the top row and the right column off the canvas: the
    // border keeps 2 pixels there, and its inner edge sits a pixel further out on the right.
    eventually("the whole border at scale 1.5", || {
        let at = |x, y| session.pixel(&output, x, y);
        at(225, 2) == BORDER
            && at(2, 100) == BORDER
            && at(449, 100) == BORDER
            && bordered(at(451, 100))
            && bordered(at(225, 301))
    });
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_no_auto_close_popup_lets_clicks_reach_its_window() {
    let session = Session::require();
    let shell = shell(&session);
    let window = shell.window("test-outputs-popup");
    expect(window.id("state")).to_have_text("closed 0");
    window.id("open").click();
    expect(window.id("state")).to_have_text("open 0");
    // the popup stays open, and the window under the pointer still takes its click
    window.id("count").click();
    expect(window.id("state")).to_have_text("open 1");
    window.id("count").click();
    expect(window.id("state")).to_have_text("open 2");
}

/// The scale of the window's output in thousandths while it is shown, `None` while it isn't.
fn scale_while_shown(window: &Window) -> Option<u32> {
    window
        .stats()
        .filter(|stats| stats.shown)
        .map(|stats| stats.scale_milli)
}

/// The user's own layout: a bar on each output at its scale, a chip that opens the panel where it
/// is clicked, and the calculator on the output with the focus.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_example_shell_on_two_outputs_at_scale_2_and_1() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let sharp = session.outputs().remove(0);
    session.swaymsg(&["output", &sharp, "scale", "2"]);
    let plain = session.create_output();
    session.swaymsg(&["output", &plain, "scale", "1"]);
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));

    let bar = shell.window("atria-bar");
    let (sharp_bar, plain_bar) = (bar.clone().on_output(&sharp), bar.on_output(&plain));
    expect(&sharp_bar).to_be_shown();
    expect(&plain_bar).to_be_shown();
    eventually("each bar at its output's scale", || {
        scale_while_shown(&sharp_bar) == Some(2000) && scale_while_shown(&plain_bar) == Some(1000)
    });

    // a chip opens the panel on the output it was clicked on, then it is closed from there
    let panel = shell.window("atria-panel");
    plain_bar.label("audio").click();
    expect(&panel).to_be_shown();
    eventually("the panel on the output at scale 1", || {
        scale_while_shown(&panel) == Some(1000)
    });
    shell.hide("atria-panel");
    expect(&panel).to_be_hidden();
    sharp_bar.label("audio").click();
    eventually("the panel on the output at scale 2", || {
        scale_while_shown(&panel) == Some(2000)
    });
    shell.hide("atria-panel");
    expect(&panel).to_be_hidden();

    // the calculator opens where the focus is
    let calculator = shell.window("atria-calculator");
    calculator.wait_until_listed();
    for (focused, scale) in [(&plain, 1000), (&sharp, 2000)] {
        session.swaymsg(&["focus", "output", focused]);
        shell.call("calculator", &[]);
        eventually("the calculator on the focused output", || {
            scale_while_shown(&calculator) == Some(scale)
        });
        // sway gives the calculator the keyboard a moment after it maps, and an earlier Escape
        // goes to the window that has it
        eventually("Escape to close the calculator", || {
            shell.keyboard().key("Escape");
            scale_while_shown(&calculator).is_none()
        });
    }
}

/// Puts sway's `focus_follows_mouse` back to its default when dropped.
struct FocusFollowsMouse<'a>(&'a Session);

impl Drop for FocusFollowsMouse<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.0.try_swaymsg(&["focus_follows_mouse", "yes"]) {
            eprintln!("focus_follows_mouse not restored: {error}");
        }
    }
}

/// The tray menu a click asks for opens in the bar that was clicked, not in the bar on the output
/// with the focus: a click on a layer bar doesn't move the compositor's focus.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_tray_menu_opens_in_the_bar_that_was_clicked_and_not_on_the_focused_output() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let focused = session.outputs().remove(0);
    let other = session.create_output();
    // with focus following the pointer, the click would move the focus to the clicked output
    session.swaymsg(&["focus_follows_mouse", "no"]);
    let _follows = FocusFollowsMouse(&session);
    session.swaymsg(&["focus", "output", &focused]);
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));

    let bar = shell.window("atria-bar");
    let (focused_bar, other_bar) = (bar.clone().on_output(&focused), bar.on_output(&other));
    expect(&focused_bar).to_be_shown();
    expect(&other_bar).to_be_shown();
    let entry = "[ ] Pause syncing";
    expect(focused_bar.role("button").with_label(entry)).to_have_count(0);
    expect(other_bar.role("button").with_label(entry)).to_have_count(0);

    // Fake Sync only offers its menu: the service answers the click with `tray-menu-requested`
    let item = other_bar.role("button").with_label("Fake Sync");
    expect(item.clone()).to_be_visible();
    item.click();
    expect(other_bar.role("button").with_label(entry)).to_be_visible();
    expect(focused_bar.role("button").with_label(entry)).to_have_count(0);
}

/// The red of the corner window `test-op-pinned` (`examples/features/output-placement`).
const RED: [u8; 3] = [0xfb, 0x49, 0x34];
/// The yellow of the window `test-op-late`.
const YELLOW: [u8; 3] = [0xfa, 0xbd, 0x2f];

const BAR: &str = "test-op-bar";
const PANEL: &str = "test-op-panel";
const MENU: &str = "test-op-menu";

/// A copy of `examples/features/output-placement` whose `settings.toml` names the outputs.
fn placement_config(pinned: &str, late: &str) -> tempfile::TempDir {
    let config = tempfile::tempdir().unwrap();
    std::fs::copy(
        repo("examples/features/output-placement/shell.slint"),
        config.path().join("shell.slint"),
    )
    .unwrap();
    std::fs::write(
        config.path().join("settings.toml"),
        format!("pinned = \"{pinned}\"\nlate = \"{late}\"\n"),
    )
    .unwrap();
    config
}

/// The outputs the windows of `namespace` are on and whether each is shown, by output.
fn instances(shell: &Shell, namespace: &str) -> Vec<(String, bool)> {
    let mut found: Vec<_> = shell
        .stats()
        .windows
        .into_iter()
        .filter(|window| window.namespace == namespace)
        .map(|window| (window.output.unwrap_or_default(), window.shown))
        .collect();
    found.sort();
    found
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_names_an_output_is_on_that_output_and_a_per_output_one_exists_there_only() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let config = placement_config(&second, "");
    let shell = Shell::start(SHELL, config.path());

    expect(&shell.window("test-op-pinned")).to_be_shown();
    eventually("the window on the second output", || {
        session.pixel(&second, 5, 5) == RED
    });
    assert_ne!(session.pixel(&first, 5, 5), RED, "not on the first output");
    assert_eq!(
        instances(&shell, "test-op-limited"),
        [(second.clone(), true)],
        "one instance, on the named output"
    );
    assert_eq!(
        instances(&shell, BAR),
        [(first, true), (second, true)],
        "a bar without `output` is on every output"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_panel_opens_on_the_output_of_the_clicked_bar_and_its_own_button_closes_only_it() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let config = placement_config(&first, "");
    let shell = Shell::start(SHELL, config.path());
    let bar = shell.window(BAR);
    let panel = shell.window(PANEL);
    let (panel_first, panel_second) = (
        panel.clone().on_output(&first),
        panel.clone().on_output(&second),
    );
    expect(&panel_first).to_be_hidden();
    expect(&panel_second).to_be_hidden();

    bar.clone()
        .on_output(&second)
        .role("button")
        .with_label("open")
        .click();
    expect(&panel_second).to_be_shown();
    expect(&panel_first).to_be_hidden();
    assert_eq!(
        instances(&shell, PANEL),
        [(first.clone(), false), (second.clone(), true)]
    );

    // by namespace it is every instance, and the window's own button hides its own
    shell.show(PANEL);
    expect(&panel_first).to_be_shown();
    expect(&panel_second).to_be_shown();
    panel_second.role("button").with_label("close").click();
    expect(&panel_second).to_be_hidden();
    expect(&panel_first).to_be_shown();

    // the same by IPC, as `atria msg show NAMESPACE --output NAME` sends it
    shell.show_on(PANEL, &second);
    expect(&panel_second).to_be_shown();
    shell.hide_on(PANEL, &first);
    expect(&panel_first).to_be_hidden();
    expect(&panel_second).to_be_shown();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn each_instance_follows_its_own_shown_while_and_a_group_excludes_on_its_own_output() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let config = placement_config(&second, "");
    let shell = Shell::start(SHELL, config.path());

    // `shown-while: Screen.name == Settings.pinned`: shown on the pinned output only
    let follow = shell.window("test-op-follow");
    expect(&follow.clone().on_output(&second)).to_be_shown();
    expect(&follow.on_output(&first)).to_be_hidden();

    // the panel and the menu are a group: the menu hides the panel on its output, not on the other
    shell.show(PANEL);
    let panel = shell.window(PANEL);
    expect(&panel.clone().on_output(&first)).to_be_shown();
    expect(&panel.clone().on_output(&second)).to_be_shown();
    shell
        .window(BAR)
        .on_output(&second)
        .role("button")
        .with_label("menu")
        .click();
    expect(&shell.window(MENU).on_output(&second)).to_be_shown();
    expect(&panel.clone().on_output(&second)).to_be_hidden();
    expect(&panel.on_output(&first)).to_be_shown();
    expect(&shell.window(MENU).on_output(&first)).to_be_hidden();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_per_output_shown_while_on_screen_name_shows_again_after_a_hide() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let shell = shell_with_two(&session);
    let gated = shell.window("test-outputs-gated");
    expect(&gated.clone().on_output(&first)).to_be_hidden();

    // the condition turns true, false and true again: a hidden per-output instance still knows
    // its own output
    for _ in 0..2 {
        shell.call("gated-set", &["true"]);
        expect(&gated.clone().on_output(&first)).to_be_shown();
        expect(&gated.clone().on_output(&second)).to_be_shown();
        shell.call("gated-set", &["false"]);
        expect(&gated.clone().on_output(&first)).to_be_hidden();
        expect(&gated.clone().on_output(&second)).to_be_hidden();
    }
}

/// The name sway gives the output after `name`: it counts the outputs it has made, and never
/// reuses a number.
fn name_after(name: &str) -> String {
    let (prefix, number) = name
        .rsplit_once('-')
        .unwrap_or_else(|| panic!("an output name like HEADLESS-2, got {name}"));
    let number: u32 = number
        .parse()
        .unwrap_or_else(|_| panic!("an output name like HEADLESS-2, got {name}"));
    format!("{prefix}-{}", number + 1)
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_names_a_missing_output_waits_hidden_and_shows_when_it_is_plugged_in() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let first = session.outputs().remove(0);
    // one made and gone, so the next one's name is known
    let burnt = session.create_output();
    session.unplug_output(&burnt);
    let coming = name_after(&burnt);
    let config = placement_config(&first, &coming);
    let shell = Shell::start(SHELL, config.path());

    let late = shell.window("test-op-late");
    expect(&late).to_be_hidden();

    let made = session.create_output();
    assert_eq!(made, coming, "sway names it as predicted");
    expect(&late).to_be_shown();
    let (_, _, _, height) = session.output_rect_of(&made);
    let middle = u32::try_from(height / 2).unwrap();
    eventually("the window on the new output", || {
        session.pixel(&made, 5, middle) == YELLOW
    });
    assert_ne!(session.pixel(&first, 5, middle), YELLOW, "not on the first");

    // and it waits again while its output is gone
    session.unplug_output(&made);
    expect(&late).to_be_hidden();
}

/// After an output is powered off and on again, a bar with nothing else to redraw draws again and
/// its clock goes on ticking without any input.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_bar_on_an_output_powered_off_and_on_is_drawn_again_and_its_clock_ticks() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/output-clock"));
    let bar = shell.window("test-output-clock").on_output("HEADLESS-1");
    expect(&bar).to_be_shown();
    let drawn = || bar.stats().map_or(0, |stats| stats.frames.drawn);

    session.swaymsg(&["output", "HEADLESS-1", "power", "off"]);
    expect(bar.id("state")).to_have_text("hidden");
    let before = drawn();
    session.swaymsg(&["output", "HEADLESS-1", "power", "on"]);
    expect(bar.id("state")).to_have_text("shown");
    eventually("the bar to draw again", || drawn() > before);
    let seconds = bar.id("seconds");
    let first = seconds.text();
    eventually("the clock to tick with no input", || {
        seconds.text() != first
    });
}
