//! The wallpaper example (`examples/features/wallpaper`) on two outputs of different scales:
//! each output draws the picture at its own pixel size, a new picture fades in, and a file that is
//! no picture leaves the old one (docs/testing.md, "End-to-end tests"). The pictures are made
//! here, in a temporary directory.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use atria_e2e::{Session, Shell, eventually, expect};

use super::{SHELL, copied_config};

type Rgb = [u8; 3];

const RED: Rgb = [0xff, 0x00, 0x00];
const BLUE: Rgb = [0x00, 0x00, 0xff];
const GREEN: Rgb = [0x00, 0xff, 0x00];

/// A PNG of `width` by `height` whose left half is `left` and whose right half is `right`.
fn picture(dir: &Path, name: &str, width: u32, height: u32, left: Rgb, right: Rgb) -> PathBuf {
    let path = dir.join(name);
    let mut encoder =
        png::Encoder::new(BufWriter::new(File::create(&path).unwrap()), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let row: Vec<u8> = (0..width)
        .flat_map(|x| if x < width / 2 { left } else { right })
        .collect();
    let data: Vec<u8> = (0..height).flat_map(|_| row.iter().copied()).collect();
    writer.write_image_data(&data).unwrap();
    writer.finish().unwrap();
    path
}

/// Whether `pixel` is `colour`, give or take what the compositor's blending does.
fn is(pixel: Rgb, colour: Rgb) -> bool {
    pixel
        .iter()
        .zip(colour)
        .all(|(&got, wanted)| got.abs_diff(wanted) <= 4)
}

/// The example, started with `wallpaper` as its first picture.
fn shell(wallpaper: &Path) -> (Shell, tempfile::TempDir) {
    let config = copied_config("examples/features/wallpaper");
    fs::write(
        config.path().join("settings.toml"),
        format!("wallpaper = {:?}\n", wallpaper.display().to_string()),
    )
    .unwrap();
    (Shell::start(SHELL, config.path()), config)
}

/// The `Images` asks the counting windows make now, as `msg why` lists them.
fn asks(shell: &Shell) -> Vec<(String, String)> {
    shell
        .why("Images")
        .windows
        .into_iter()
        .flat_map(|window| {
            window
                .asks
                .into_iter()
                .map(move |ask| (window.window.clone(), ask))
        })
        .collect()
}

/// The physical size of `output`, at `scale`, in which sway's mode is `mode`.
fn output_at(session: &Session, output: &str, mode: &str, scale: &str) {
    session.swaymsg(&["output", output, "mode", mode, "scale", scale]);
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn each_output_draws_the_picture_at_its_own_pixel_size() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let pictures = tempfile::tempdir().unwrap();
    // 4 to 1, so a 16 to 9 output crops its sides: the middle keeps the halves' edge
    let wall = picture(pictures.path(), "wall.png", 800, 200, RED, BLUE);
    let first = session.outputs().remove(0);
    let second = session.create_output();
    output_at(&session, &first, "1920x1080", "1");
    output_at(&session, &second, "1280x720", "2");

    let (shell, _config) = shell(&wall);
    let window = shell.window("test-wallpaper");
    expect(&window.clone().on_output(&first)).to_be_shown();
    expect(&window.on_output(&second)).to_be_shown();

    for (output, width, height) in [(&first, 1920, 1080), (&second, 1280, 720)] {
        eventually("the picture's halves on the output", || {
            is(session.pixel(output, 100, height / 2), RED)
                && is(session.pixel(output, width - 100, height / 2), BLUE)
        });
        assert!(is(session.pixel(output, 10, 10), RED), "{output}'s corner");
        assert!(
            is(session.pixel(output, width - 10, height - 10), BLUE),
            "{output}'s far corner"
        );
    }
    // each output's window asks for its own size, in its own scale
    let windows: BTreeSet<String> = asks(&shell).into_iter().map(|(window, _)| window).collect();
    assert_eq!(
        windows.len(),
        2,
        "one window per output asks for the picture: {windows:?}"
    );
}

/// Samples `output` until its middle left pixel is `to`; whether a sample between `from` and `to`
/// was seen on the way.
fn fade_seen(session: &Session, output: &str, from: Rgb, to: Rgb) -> bool {
    let started = Instant::now();
    let mut between = false;
    loop {
        let pixel = session.pixel(output, 100, 300);
        if is(pixel, to) {
            return between;
        }
        between |= !is(pixel, from);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "never reached {to:?}, last {pixel:?}"
        );
    }
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_new_picture_fades_in_and_a_file_that_is_no_picture_changes_nothing() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let pictures = tempfile::tempdir().unwrap();
    let first_picture = picture(pictures.path(), "first.png", 800, 600, RED, RED);
    let second_picture = picture(pictures.path(), "second.png", 800, 600, GREEN, GREEN);
    let not_a_picture = pictures.path().join("notes.png");
    fs::write(&not_a_picture, "this is text").unwrap();
    let output = session.outputs().remove(0);
    output_at(&session, &output, "1920x1080", "1");

    let (shell, _config) = shell(&first_picture);
    expect(&shell.window("test-wallpaper")).to_be_shown();
    eventually("the first picture", || {
        is(session.pixel(&output, 100, 300), RED)
    });

    shell.call("set", &[&second_picture.display().to_string()]);
    assert!(
        fade_seen(&session, &output, RED, GREEN),
        "a sample that is neither red nor green while the picture fades in"
    );

    shell.call("set", &[&not_a_picture.display().to_string()]);
    eventually("the file to be asked for", || {
        asks(&shell)
            .iter()
            .any(|(_, ask)| ask.contains("notes.png"))
    });
    // sampled for longer than the fade: a picture that did load would show within it
    let watched = Instant::now();
    while watched.elapsed() < Duration::from_millis(800) {
        assert!(
            is(session.pixel(&output, 100, 300), GREEN),
            "the old picture stays"
        );
    }
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_old_picture_is_let_go_once_the_new_one_has_faded_in() {
    let session = Session::require();
    let _kept = session.keep_outputs();
    let pictures = tempfile::tempdir().unwrap();
    let first_picture = picture(pictures.path(), "first.png", 800, 600, RED, RED);
    let second_picture = picture(pictures.path(), "second.png", 800, 600, GREEN, GREEN);
    let output = session.outputs().remove(0);
    output_at(&session, &output, "1920x1080", "1");

    let (shell, _config) = shell(&first_picture);
    expect(&shell.window("test-wallpaper")).to_be_shown();
    eventually("the first picture", || {
        is(session.pixel(&output, 100, 300), RED)
    });

    shell.call("set", &[&second_picture.display().to_string()]);
    assert!(
        fade_seen(&session, &output, RED, GREEN),
        "a sample that is neither red nor green while the picture fades in"
    );
    // the old picture is asked for while the fade runs, and not once it has ended
    eventually("only the new picture to be asked for", || {
        let asks = asks(&shell);
        asks.iter().any(|(_, ask)| ask.contains("second.png"))
            && !asks.iter().any(|(_, ask)| ask.contains("first.png"))
    });
    assert!(is(session.pixel(&output, 100, 300), GREEN));
}
