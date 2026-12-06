//! A window with `inhibit-idle: true` from its first frame holds the session awake; the same
//! window with the flag off lets it idle. The configs are `e2e/inhibit-idle` and
//! `e2e/inhibit-idle-off`.

use std::time::Duration;

use atria_e2e::{Compositor, Session, Shell, expect, repo};

use super::{SHELL, wait};

/// Longer than the probe's 2 s timeout, so a session that isn't held has gone idle.
const PAST_TIMEOUT: Duration = Duration::from_secs(4);

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_inhibits_idle_from_its_first_frame_holds_the_session_awake() {
    // TODO: Hyprland checks a layer's visibility only when an inhibitor is made, destroyed or the
    // focus changes; a layer that maps after the request is not rechecked
    if Session::require().compositor() == Compositor::Hyprland {
        return;
    }
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/inhibit-idle"));
    expect(&shell.window("test-inhibit-keep")).to_be_shown();
    wait(PAST_TIMEOUT);
    expect(shell.window("test-inhibit-probe").id("state")).to_have_text("active");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_without_inhibit_idle_lets_the_session_idle() {
    let shell = Shell::start(
        SHELL,
        repo("crates/runtime/atria/tests/e2e/inhibit-idle-off"),
    );
    expect(shell.window("test-inhibit-probe").id("state")).to_have_text("idle");
}
