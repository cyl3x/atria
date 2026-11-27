//! A raster image drawn far below its size is filtered by the default (software) renderer: its
//! pixels are the mean of what they cover, not one sampled pixel of it.

use std::fs::File;
use std::io::{BufWriter, Write as _};

use atria_e2e::{Session, Shell, eventually, expect};

use super::{SHELL, copied_config};

const SIDE: u32 = 256;

/// One white pixel in three, in columns: any sample of it is black or white, its mean is 85.
fn striped_icon(path: &std::path::Path) {
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path).unwrap()), SIDE, SIDE);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let mut stream = writer.stream_writer().unwrap();
    let row: Vec<u8> = (0..SIDE)
        .flat_map(|x| if x % 3 == 0 { [0xff; 3] } else { [0; 3] })
        .collect();
    for _ in 0..SIDE {
        stream.write_all(&row).unwrap();
    }
    stream.finish().unwrap();
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_shrunk_icon_is_not_all_or_nothing() {
    let session = Session::require();
    let config = copied_config("crates/runtime/atria/tests/e2e/raster");
    striped_icon(&config.path().join("icon.png"));
    let shell = Shell::start(SHELL, config.path());
    let window = shell.window("test-raster-icon");
    window.wait_until_listed();
    expect(&window).to_be_shown();
    let output = session.outputs().remove(0);
    eventually("the icon's pixels to be a mean of the stripes", || {
        (0..16).all(|x| {
            let [red, green, blue] = session.pixel(&output, x, 8);
            red == green && green == blue && red.abs_diff(85) <= 20
        })
    });
}
