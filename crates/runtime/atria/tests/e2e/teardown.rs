//! What happens to a popup, a fade and a request when the window they belong to goes: a reload
//! drops the windows and makes them again, a hide takes one away, an unplugged output takes its
//! windows. The services outlive all of it (docs/architecture.md, "Configuration"), so what is
//! asked of them is there for the new windows, and nothing of the old ones stays: not a popup on
//! the screen, not a read of data, not the keyboard.

use std::time::{Duration, Instant};

use atria_e2e::{Session, Shell, eventually, expect, repo};

use super::{SHELL, error_lines, wait};

const POPUP_WANTS: &str = "crates/runtime/atria/tests/e2e/popup-wants";
const LINGER: &str = "crates/runtime/atria/tests/e2e/linger";
const TEARDOWN: &str = "crates/runtime/atria/tests/e2e/teardown";

/// The popup's colour and the window's behind it, in the popups' test windows.
const POPUP: [u8; 3] = [0x60, 0x60, 0x60];
const WINDOW: [u8; 3] = [0x20, 0x20, 0x20];
/// Where the popup is, in the output's pixels, for a window of 300 px in its top left corner.
const INSIDE_POPUP: (u32, u32) = (50, 60);
/// The width of the test windows.
const WIDTH: u32 = 300;

fn popup_pixel(session: &Session, output: &str) -> [u8; 3] {
    session.pixel(output, INSIDE_POPUP.0, INSIDE_POPUP.1)
}

/// [`popup_pixel`] for a window in the top right corner.
fn popup_pixel_at_right(session: &Session, output: &str) -> [u8; 3] {
    let (_, _, width, _) = session.output_rect_of(output);
    let left = u32::try_from(width).unwrap_or(WIDTH) - WIDTH;
    session.pixel(output, left + INSIDE_POPUP.0, INSIDE_POPUP.1)
}

/// The windows that want `System` data now, as `msg stats` lists them.
fn demanding_system(shell: &Shell, namespace: &str) -> Vec<String> {
    shell
        .stats()
        .services
        .iter()
        .find(|service| service.global == "System")
        .map(|service| {
            service
                .demanded_by
                .iter()
                .filter(|window| window.starts_with(namespace))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn assert_no_errors(shell: &Shell) {
    let errors = error_lines(shell);
    assert!(
        errors.is_empty(),
        "the shell logged errors:\n{}",
        errors.join("\n")
    );
}

/// A reload with a popup open drops the window with it: no popup of the old window stays on the
/// screen or wants data, the keyboard is the new window's, and the popup opens again in it.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_with_a_popup_open_leaves_none_of_the_old_one_and_the_popup_opens_again() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo(POPUP_WANTS));
    let window = shell.window("test-popup-wants");
    expect(&window).to_be_shown();
    expect(&window).to_have_keyboard();

    window.id("open").click();
    expect(window.id("popup")).to_be_visible();
    eventually("the popup on the screen", || {
        popup_pixel(&session, &output) == POPUP
    });
    eventually("the popup's read", || {
        !demanding_system(&shell, "test-popup-wants").is_empty()
    });

    let loads = shell.stats().config.loads;
    shell.reload().unwrap();
    assert_eq!(shell.stats().config.loads, loads + 1);

    expect(&window).to_be_shown();
    expect(&window).to_have_keyboard();
    expect(window.id("open")).to_be_visible();
    expect(window.id("popup")).to_have_count(0);
    eventually("the old popup off the screen", || {
        popup_pixel(&session, &output) == WINDOW
    });
    assert!(
        demanding_system(&shell, "test-popup-wants").is_empty(),
        "the old popup's read stays: {:?}",
        demanding_system(&shell, "test-popup-wants")
    );

    window.id("open").click();
    expect(window.id("popup")).to_be_visible();
    eventually("the popup on the screen again", || {
        popup_pixel(&session, &output) == POPUP
    });
    eventually("its read again", || {
        demanding_system(&shell, "test-popup-wants").len() == 1
    });
    shell.keyboard().key("Escape");
    eventually("the popup closed by Escape", || {
        popup_pixel(&session, &output) == WINDOW
            && demanding_system(&shell, "test-popup-wants").is_empty()
    });
    assert_no_errors(&shell);
}

/// A reload while a window fades out takes the window that was leaving: the new one is hidden as
/// at startup, nothing of the old fade is left on the screen or fires later, and it shows again.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_reload_while_a_window_lingers_ends_hidden_and_the_window_shows_again() {
    const FADE: Duration = Duration::from_millis(3000);
    // in the part of the window over the always-shown one's lower half (`#202020`)
    const POINT: (u32, u32) = (95, 60);
    const UNDER: [u8; 3] = [0x20, 0x20, 0x20];
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo(LINGER));
    let window = shell.window("test-linger");
    let under = shell.window("test-linger-under");
    expect(&under).to_be_shown();

    shell.show("test-linger");
    expect(&window).to_be_shown();
    // the fade in has gone far enough for the white to show over the grey
    eventually("the window painted over the one below", || {
        session.pixel(&output, POINT.0, POINT.1)[0] > 0x80
    });
    shell.hide("test-linger");
    assert!(
        window.stats().is_some_and(|stats| stats.shown),
        "the hidden window lingers"
    );

    let reloading = Instant::now();
    shell.reload().unwrap();
    expect(&window).to_be_hidden();
    eventually("the fading window off the screen", || {
        session.pixel(&output, POINT.0, POINT.1) == UNDER
    });
    assert!(
        reloading.elapsed() < FADE / 2,
        "the old window faded out by itself: {:?}",
        reloading.elapsed()
    );

    // past where the old linger would have ended: nothing of it shows or hides the new window
    wait(FADE + Duration::from_millis(300));
    expect(&window).to_be_hidden();
    assert_eq!(session.pixel(&output, POINT.0, POINT.1), UNDER);
    shell.opens(&window, || shell.show("test-linger"));
    expect(&window).to_be_shown();
    eventually("the window painted again", || {
        session.pixel(&output, POINT.0, POINT.1)[0] > 0x80
    });
    shell.hide("test-linger");
    eventually("the linger to end", || {
        window.stats().is_some_and(|stats| !stats.shown)
    });
    assert_no_errors(&shell);
}

/// A window hidden with its popup open takes the popup (and its read of data) with it, the
/// keyboard goes back to the window that had it before, and the window opens again with the popup
/// closed and able to open.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn hiding_a_window_with_its_popup_open_ends_the_popup_and_gives_the_keyboard_back() {
    let session = Session::require();
    let output = session.outputs().remove(0);
    let shell = Shell::start(SHELL, repo(TEARDOWN));
    let menu = shell.window("test-teardown-menu");
    let under = shell.window("test-teardown-under");
    expect(&under).to_have_keyboard();
    expect(&menu).to_be_hidden();

    shell.show("test-teardown-menu");
    expect(&menu).to_have_keyboard();
    assert!(!under.keyboard_focused(), "the menu took the keyboard");
    menu.id("open").click();
    expect(menu.id("popup")).to_be_visible();
    eventually("the popup on the screen", || {
        popup_pixel_at_right(&session, &output) == POPUP
    });
    eventually("the popup's read", || {
        !demanding_system(&shell, "test-teardown-menu").is_empty()
    });

    shell.hide("test-teardown-menu");
    expect(&menu).to_be_hidden();
    eventually("the popup and the window off the screen", || {
        let pixel = popup_pixel_at_right(&session, &output);
        pixel != POPUP && pixel != WINDOW
    });
    eventually("the popup's read gone", || {
        demanding_system(&shell, "test-teardown-menu").is_empty()
    });
    expect(&under).to_have_keyboard();
    assert_eq!(
        session.focused_window(),
        None,
        "a layer surface has the keyboard"
    );

    shell.show("test-teardown-menu");
    expect(&menu).to_be_shown();
    expect(&menu).to_have_keyboard();
    expect(menu.id("open")).to_be_visible();
    expect(menu.id("popup")).to_have_count(0);
    eventually("the window without its popup", || {
        popup_pixel_at_right(&session, &output) == WINDOW
    });
    menu.id("open").click();
    expect(menu.id("popup")).to_be_visible();
    eventually("the popup on the screen again", || {
        popup_pixel_at_right(&session, &output) == POPUP
    });
    eventually("its read again", || {
        demanding_system(&shell, "test-teardown-menu").len() == 1
    });
    assert_no_errors(&shell);
}

/// An output unplugged under a window with its popup open takes both, the other output's window
/// doesn't notice, and a window comes to the next output that is plugged in, with no popup.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_output_unplugged_under_an_open_popup_takes_it_and_the_next_output_gets_the_window() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    assert_eq!(
        session.outputs().len(),
        1,
        "this test starts from one output"
    );
    let first = session.outputs().remove(0);
    let second = session.create_output();
    let shell = Shell::start(SHELL, repo(TEARDOWN));
    let per_output = shell.window("test-teardown-per");
    let on_first = per_output.clone().on_output(&first);
    let on_second = per_output.clone().on_output(&second);
    expect(&on_first).to_be_shown();
    expect(&on_second).to_be_shown();

    on_second.id("open").click();
    expect(on_second.id("popup")).to_be_visible();
    eventually("the popup on the second output", || {
        popup_pixel(&session, &second) == POPUP
    });
    eventually("the popup's read", || {
        !demanding_system(&shell, "test-teardown-per").is_empty()
    });
    assert_eq!(
        popup_pixel(&session, &first),
        WINDOW,
        "the popup is on the first output too"
    );

    session.unplug_output(&second);
    eventually("the unplugged output's window gone", || {
        shell
            .stats()
            .windows
            .iter()
            .all(|window| window.output.as_deref() != Some(second.as_str()))
    });
    eventually("the popup's read gone with its window", || {
        demanding_system(&shell, "test-teardown-per").is_empty()
    });
    expect(&on_first).to_be_shown();
    expect(on_first.id("popup")).to_have_count(0);
    assert_eq!(popup_pixel(&session, &first), WINDOW);
    assert!(
        shell.window("test-teardown-under").stats().is_some(),
        "the shell lists its other windows"
    );

    let third = session.create_output();
    let on_third = per_output.on_output(&third);
    expect(&on_third).to_be_shown();
    expect(on_third.id("popup")).to_have_count(0);
    eventually("the window on the new output", || {
        popup_pixel(&session, &third) == WINDOW
    });
    on_third.id("open").click();
    expect(on_third.id("popup")).to_be_visible();
    eventually("the popup on the new output", || {
        popup_pixel(&session, &third) == POPUP
    });
    assert_no_errors(&shell);
}
