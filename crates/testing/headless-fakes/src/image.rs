//! Pictures the fakes make up from colours a scenario names: album art as PNG files, tray icons
//! as ARGB pixmaps.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use serde::Deserialize;

use crate::Error;

/// A colour from `#rrggbb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Colour {
    red: u8,
    green: u8,
    blue: u8,
}

impl TryFrom<String> for Colour {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let invalid = || format!("{text:?} is no colour, colours are #rrggbb");
        let hex = text.strip_prefix('#').ok_or_else(invalid)?;
        if hex.len() != 6 || !hex.is_ascii() {
            return Err(invalid());
        }
        let channel = |at: usize| {
            hex.get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(invalid)
        };
        Ok(Self {
            red: channel(0)?,
            green: channel(2)?,
            blue: channel(4)?,
        })
    }
}

/// `weight` parts in 255 of `to`, the rest `from`.
fn mix(from: u8, to: u8, weight: u32) -> u8 {
    let mixed = (u32::from(from) * (255 - weight) + u32::from(to) * weight) / 255;
    u8::try_from(mixed).unwrap_or(u8::MAX)
}

/// How much of the pixel at `x`, `y` a disc filling a square of `side` pixels covers, in 255ths:
/// 4×4 samples per pixel, so its edge is smooth.
fn coverage(x: u32, y: u32, side: u32) -> u32 {
    // in eighths of a pixel: samples at the centres of a 4×4 grid, and the disc's centre
    let centre = side * 4;
    let radius = side * 4;
    let mut inside = 0;
    for sample_y in 0..4 {
        for sample_x in 0..4 {
            let dx = (x * 8 + sample_x * 2 + 1).abs_diff(centre);
            let dy = (y * 8 + sample_y * 2 + 1).abs_diff(centre);
            if dx * dx + dy * dy <= radius * radius {
                inside += 1;
            }
        }
    }
    inside * 255 / 16
}

/// Writes a square cover of `side` pixels: a diagonal gradient from `from` to `to` with a record
/// in the middle, a third as bright as `from`.
pub(crate) fn write_cover(path: &Path, side: u32, from: Colour, to: Colour) -> Result<(), Error> {
    let span = (side - 1).max(1) * 2;
    let mut pixels = Vec::new();
    for y in 0..side {
        for x in 0..side {
            let weight = (x + y) * 255 / span;
            let background = [
                mix(from.red, to.red, weight),
                mix(from.green, to.green, weight),
                mix(from.blue, to.blue, weight),
            ];
            // the record takes the middle half
            let (rx, ry) = (
                (x * 2).saturating_sub(side / 2),
                (y * 2).saturating_sub(side / 2),
            );
            let record = if rx < side && ry < side {
                coverage(rx, ry, side)
            } else {
                0
            };
            pixels.extend([
                mix(background[0], from.red / 3, record),
                mix(background[1], from.green / 3, record),
                mix(background[2], from.blue / 3, record),
            ]);
        }
    }
    let encode = |source| Error::Encode {
        path: path.to_owned(),
        source,
    };
    let file = File::create(path).map_err(|source| Error::Write {
        path: path.to_owned(),
        source,
    })?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), side, side);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(encode)?;
    writer.write_image_data(&pixels).map_err(encode)?;
    writer.finish().map_err(encode)
}

/// A disc of `colour` on transparent, `side` pixels square, as a tray item's pixmaps are: ARGB32
/// in network byte order.
pub(crate) fn disc(side: u32, colour: Colour) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..side {
        for x in 0..side {
            let alpha = u8::try_from(coverage(x, y, side)).unwrap_or(u8::MAX);
            pixels.extend([alpha, colour.red, colour.green, colour.blue]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_six_hex_digits() {
        assert_eq!(
            Colour::try_from("#2e86de".to_owned()),
            Ok(Colour {
                red: 0x2e,
                green: 0x86,
                blue: 0xde
            })
        );
        for invalid in ["2e86de", "#2e86d", "#2e86dez", "#ääää"] {
            assert!(Colour::try_from(invalid.to_owned()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_disc_is_opaque_inside_and_clear_in_the_corners() {
        let colour = Colour::try_from("#ff0000".to_owned()).unwrap();
        let pixels = disc(16, colour);
        assert_eq!(pixels.len(), 16 * 16 * 4);
        let alpha = |x: usize, y: usize| pixels[(y * 16 + x) * 4];
        assert_eq!(alpha(8, 8), 255);
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(pixels[(8 * 16 + 8) * 4 + 1], 0xff);
    }
}
