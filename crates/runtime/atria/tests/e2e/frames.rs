//! One frame per update: a window draws once for an update that arrives as two wake-ups of the
//! event loop, and an auto-sized window draws once at its new size.

use std::time::Duration;

use atria_e2e::{Session, Shell, Window, eventually_within, expect, repo};

use super::{SHELL, wait};

const TICKS: &str = "5";

/// The five updates of the timers, one a second from `start-ticks`, and a margin.
const UPDATES: Duration = Duration::from_secs(15);

/// A late wake-up of the event loop would draw a sixth frame in this time.
const QUIET: Duration = Duration::from_millis(300);

fn shell(config: &str, gpu: bool) -> Shell {
    let builder = Shell::builder(SHELL, repo(config));
    if gpu {
        builder.env("ATRIA_RENDERER", "gpu").start()
    } else {
        builder.start()
    }
}

fn five_ticks(window: &Window) {
    eventually_within(UPDATES, "five ticks", || window.id("count").text() == TICKS);
    wait(QUIET);
}

fn one_frame_per_update_with_an_animated_length(gpu: bool) {
    let shell = shell("crates/runtime/atria/tests/e2e/frames-animated", gpu);
    let window = shell.window("test-frames-animated");
    expect(&window).to_be_shown();
    wait(Duration::from_millis(500));
    let mark = shell.events().mark();
    shell.call("start-ticks", &[]);
    // no request meanwhile: one moves the animation clock and draws the window again
    five_ticks(&window);
    let frames = mark.count_with("frame_committed", |fields| {
        fields["window"] == "test-frames-animated"
    });
    assert_eq!(window.id("count").text(), TICKS);
    assert_eq!(frames, 5, "the frames of five updates");
}

fn one_frame_per_size_change(gpu: bool) {
    let shell = shell("crates/runtime/atria/tests/e2e/frames-resize", gpu);
    let window = shell.window("test-frames-resize");
    expect(&window).to_be_shown();
    wait(Duration::from_millis(500));
    let mark = shell.events().mark();
    shell.call("start-ticks", &[]);
    five_ticks(&window);
    let of = |width: u64| {
        mark.count_with("frame_committed", |fields| {
            fields["window"] == "test-frames-resize"
                && fields["width"] == width
                && fields["height"] == 20
        })
    };
    // the widths of updates 1 to 5: 80, 120, 40, 80, 120
    let sizes = [of(40), of(80), of(120)];
    let frames = mark.count_with("frame_committed", |fields| {
        fields["window"] == "test-frames-resize"
    });
    assert_eq!(window.id("count").text(), TICKS);
    assert_eq!(sizes, [1, 2, 2], "one frame at each new size");
    assert_eq!(frames, 5, "no frame at another size");
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_update_draws_one_frame_though_an_animated_length_is_evaluated() {
    one_frame_per_update_with_an_animated_length(false);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_update_draws_one_frame_though_an_animated_length_is_evaluated_on_the_gpu() {
    one_frame_per_update_with_an_animated_length(true);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_auto_sized_window_draws_one_frame_at_each_new_size() {
    one_frame_per_size_change(false);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn an_auto_sized_window_draws_one_frame_at_each_new_size_on_the_gpu() {
    one_frame_per_size_change(true);
}

/// A compositor that answers no configure leaves the window drawing at the size it has.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_whose_new_size_is_never_answered_draws_at_the_size_it_has() {
    let session = Session::require();
    let shell = shell("crates/runtime/atria/tests/e2e/frames-resize", false);
    let window = shell.window("test-frames-resize");
    expect(&window).to_be_shown();
    wait(Duration::from_millis(300));
    let mark = shell.events().mark();
    let frozen = session.freeze_compositor();
    // the first update, a second after the call, asks for 80 px
    shell.call("start-ticks", &[]);
    wait(Duration::from_millis(1300));
    let drawn = mark.count_with("frame_committed", |fields| {
        fields["window"] == "test-frames-resize" && fields["width"] == 40
    });
    drop(frozen);
    assert_eq!(drawn, 1, "one frame at the old size, once the wait is over");
}

fn drawn(window: &Window) -> u64 {
    window.stats().map_or(0, |stats| stats.frames.drawn)
}

/// A `Marquee` draws nothing while its content fits, nor during a rest, and frames while it moves.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_marquee_draws_no_frames_while_it_rests() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/marquee"));
    let fits = shell.window("test-marquee-fits");
    let wide = shell.window("test-marquee-wide");
    expect(&fits).to_be_shown();
    expect(&wide).to_be_shown();
    wait(Duration::from_millis(500));
    let fits_before = drawn(&fits);
    let wide_before = drawn(&wide);
    // inside the 3 s start rest, which began when the window was shown
    wait(Duration::from_secs(2));
    let fits_resting = drawn(&fits) - fits_before;
    let wide_resting = drawn(&wide) - wide_before;
    eprintln!("e2e marquee: frames in 2 s: fits {fits_resting}, wide at rest {wide_resting}");
    assert_eq!(fits_resting, 0, "the fitting content drew");
    assert!(wide_resting <= 2, "the rest drew {wide_resting} frames");

    // the rest ends about 3 s after the window was shown
    wait(Duration::from_millis(1200));
    let moving_before = drawn(&wide);
    wait(Duration::from_secs(1));
    let moving = drawn(&wide) - moving_before;
    eprintln!("e2e marquee: frames in 1 s while moving: {moving}");
    assert!(moving >= 8, "the content moved with {moving} frames");
    assert_eq!(drawn(&fits) - fits_before, 0, "the fitting content drew");
}
