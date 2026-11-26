//! A big picture in a global: a window that never reads it doesn't decode it, and the window that
//! shows it still draws it (docs/testing.md, "End-to-end tests"). The picture is made here: a
//! uniform red PNG of 4096 by 4096, a few KB on disk and 64 MiB decoded. And what a window drew
//! goes back to the kernel a moment after it hides.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use atria_e2e::{Session, Shell, eventually, expect};

use super::{SHELL, copied_config};

const SIDE: u32 = 4096;
const DECODED: i64 = SIDE as i64 * SIDE as i64 * 4;
const PLAIN: [&str; 3] = [
    "test-picture-plain-1",
    "test-picture-plain-2",
    "test-picture-plain-3",
];

fn red_picture(path: &Path, side: u32) {
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path).unwrap()), side, side);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let mut stream = writer.stream_writer().unwrap();
    let row: Vec<u8> = (0..side).flat_map(|_| [0xff, 0, 0]).collect();
    for _ in 0..side {
        std::io::Write::write_all(&mut stream, &row).unwrap();
    }
    stream.finish().unwrap();
}

fn started() -> (Shell, tempfile::TempDir) {
    let config = copied_config("crates/runtime/atria/tests/e2e/pictures");
    red_picture(&config.path().join("picture.png"), SIDE);
    assert!(
        fs::metadata(config.path().join("picture.png"))
            .unwrap()
            .len()
            < 1 << 20
    );
    let shell = Shell::start(SHELL, config.path());
    for namespace in PLAIN.into_iter().chain(["test-picture-shown"]) {
        let window = shell.window(namespace);
        window.wait_until_listed();
        expect(&window).to_be_shown();
    }
    (shell, config)
}

/// Each window adds what creating it cost; the first one also pays for first-use setup, so the
/// second smallest of the three that never read the picture is the one that shows what a window
/// costs. Decoding the picture there would add 64 MiB.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_window_that_never_reads_a_global_picture_does_not_decode_it() {
    let (shell, _config) = started();
    let stats = shell.stats();
    let mut heaps: Vec<i64> = PLAIN
        .into_iter()
        .map(|namespace| {
            stats
                .windows
                .iter()
                .find(|window| window.namespace == namespace)
                .and_then(|window| window.creation_heap)
                .unwrap_or_else(|| panic!("{namespace} has no creation heap"))
        })
        .collect();
    heaps.sort_unstable();
    assert!(
        heaps[1] < 1 << 20,
        "windows that never read the picture added {heaps:?} bytes; one decode is {DECODED}"
    );
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_window_that_reads_a_global_picture_draws_it() {
    let session = Session::require();
    let (shell, _config) = started();
    let window = shell.window("test-picture-shown");
    eventually("the picture's window to draw", || {
        window.stats().is_some_and(|stats| stats.frames.drawn > 0)
    });
    let output = session.outputs().remove(0);
    eventually("the picture's red at the output's corner", || {
        let [red, green, blue] = session.pixel(&output, 4, 4);
        red > 0xf0 && green < 0x10 && blue < 0x10
    });
}

/// A window that drew a 2048 by 2048 picture while shown: the decoded picture and the renderer's
/// texture are freed when it hides, and the trim that follows an unmap gives their pages back to
/// the kernel, where glibc would keep them in its heap. Shown twice: glibc maps the first big
/// blocks on their own and returns them as they are freed, then serves blocks of that size from
/// its heap.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn what_a_hidden_window_freed_goes_back_to_the_kernel() {
    const PICTURE: u64 = 2048 * 2048 * 4;
    let config = copied_config("crates/runtime/atria/tests/e2e/hide-trim");
    red_picture(&config.path().join("picture.png"), 2048);
    let shell = Shell::start(SHELL, config.path());
    let window = shell.window("test-hidden-picture");
    window.wait_until_listed();
    let anon = || shell.stats().process.memory.rss_anon;
    let mut shown = 0;
    for _ in 0..2 {
        let drawn = window.stats().map_or(0, |stats| stats.frames.drawn);
        shell.show("test-hidden-picture");
        eventually("the picture's window to draw", || {
            window
                .stats()
                .is_some_and(|stats| stats.frames.drawn > drawn)
        });
        shown = anon();
        shell.hide("test-hidden-picture");
        expect(&window).to_be_hidden();
    }
    eventually(
        "what the hidden window freed to go back to the kernel",
        || anon() < shown.saturating_sub(PICTURE / 2),
    );
}

/// A picture only a popup reads is asked for when the popup draws: the popup's frames settle the
/// window's demand, which no frame of the window itself would.
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_picture_only_a_popup_shows_is_loaded_and_drawn() {
    let session = Session::require();
    let home = tempfile::tempdir().unwrap();
    red_picture(&home.path().join("picture.png"), 8);
    let config = copied_config("crates/runtime/atria/tests/e2e/popup-picture");
    let shell = Shell::builder(SHELL, config.path())
        .env("HOME", home.path().to_string_lossy())
        .start();
    let window = shell.window("test-popup-picture");
    expect(&window).to_be_shown();
    window.id("open").click();
    window.id("reveal").click();
    let output = session.outputs().remove(0);
    // the popup hangs under the bar, which is 40 pixels tall
    eventually("the popup's picture", || {
        let [red, green, blue] = session.pixel(&output, 20, 60);
        red > 0xf0 && green < 0x10 && blue < 0x10
    });
}
