//! One frame per update: a window draws once for a change of its content, with an animated
//! property evaluated or not, and an auto-sized window draws once at its new size.

use std::time::Duration;

use atria_e2e::{Shell, expect, repo};

use super::{SHELL, wait};

const TICKS: &str = "5";

/// The five updates of the timers, one a second from the shell's start, and a margin.
const UPDATES: Duration = Duration::from_millis(5000);

fn shell(config: &str, software: bool) -> Shell {
    let builder = Shell::builder(SHELL, repo(config));
    if software {
        builder.env("ATRIA_RENDERER", "software").start()
    } else {
        builder.start()
    }
}

fn one_frame_per_update_with_an_animated_length(software: bool) {
    let shell = shell("crates/runtime/atria/tests/e2e/frames-animated", software);
    let window = shell.window("test-frames-animated");
    expect(&window).to_be_shown();
    wait(Duration::from_millis(500));
    let mark = shell.events().mark();
    // no request meanwhile: one moves the animation clock and draws the window again
    wait(UPDATES);
    let frames = mark.count_with("frame_committed", |fields| {
        fields["window"] == "test-frames-animated"
    });
    assert_eq!(window.id("count").text(), TICKS);
    assert_eq!(frames, 5, "the frames of five updates");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_update_draws_one_frame_though_an_animated_length_is_evaluated() {
    one_frame_per_update_with_an_animated_length(false);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_update_draws_one_frame_though_an_animated_length_is_evaluated_in_software() {
    one_frame_per_update_with_an_animated_length(true);
}
