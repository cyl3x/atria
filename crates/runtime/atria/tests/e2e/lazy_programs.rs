//! Shader programs are linked when a first draw needs them (docs/performance.md, "Lazy GL
//! programs"): a window that draws gradients, an image, a blur and a concave path right after the
//! shell started shows each of them, so no program is missing when it is first used.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use atria_e2e::{Session, Shell, eventually, expect};

use super::{SHELL, copied_config};

fn magenta_picture(path: &Path) {
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path).unwrap()), 8, 8);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let pixels: Vec<u8> = (0..64).flat_map(|_| [0xff, 0, 0xff]).collect();
    writer.write_image_data(&pixels).unwrap();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn gradients_an_image_a_blur_and_a_path_draw_in_the_first_frames() {
    let session = Session::require();
    let config = copied_config("crates/runtime/atria/tests/e2e/lazy-programs");
    magenta_picture(&config.path().join("magenta.png"));
    let shell = Shell::builder(SHELL, config.path())
        .env("ATRIA_RENDERER", "gpu")
        .start();
    let window = shell.window("test-lazy-programs");
    window.wait_until_listed();
    expect(&window).to_be_shown();
    eventually("the window to draw", || {
        window.stats().is_some_and(|stats| stats.frames.drawn > 0)
    });
    let output = session.outputs().remove(0);
    let scale = session.output_scale();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a pixel count of a few hundred"
    )]
    let at = |x: f64, y: f64| {
        session.pixel(
            &output,
            (x * scale).round() as u32,
            (y * scale).round() as u32,
        )
    };

    eventually("a linear gradient's red", || {
        let [red, green, blue] = at(20.0, 20.0);
        red > 0xf0 && green < 0x10 && blue < 0x10
    });
    eventually("a radial gradient's green", || {
        let [red, green, blue] = at(60.0, 20.0);
        green > 0xf0 && red < 0x10 && blue < 0x10
    });
    eventually("a conic gradient's blue", || {
        let [red, green, blue] = at(100.0, 20.0);
        blue > 0xf0 && red < 0x10 && green < 0x10
    });
    eventually("an image's magenta", || {
        let [red, green, blue] = at(140.0, 20.0);
        red > 0xf0 && blue > 0xf0 && green < 0x10
    });
    eventually("a blurred shadow's red beside its box", || {
        let [red, _, blue] = at(188.0, 20.0);
        red > blue.saturating_add(0x20)
    });
    eventually("a concave path's orange, and nothing in its notch", || {
        let [red, green, _] = at(270.0, 30.0);
        let [notch_red, notch_green, _] = at(250.0, 30.0);
        red > 0xf0 && (0x60..0xa0).contains(&green) && notch_red < 0x80 && notch_green < 0x80
    });
}
