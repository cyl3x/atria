//! Pictures from files a config names, as pixels of exactly the size asked: the path rules and
//! the decoder with its limits. Icons have their own, tighter path (`decode.rs`).

use std::io::Cursor;
use std::path::{Path, PathBuf};

use atria_core::Pixels;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder as _, imageops::FilterType};

use atria_pictures::files::read_regular;

/// The largest file read.
const FILE_CAP: u64 = 64 << 20;
/// The most pixels a picture may have: a 9000 by 7000 photograph passes, a decompression bomb
/// doesn't.
const MAX_PIXELS: u64 = 64_000_000;
/// What decoding may allocate.
const MAX_ALLOC: u64 = 512 << 20;
/// The longest side asked for.
pub(crate) const MAX_SIDE: u32 = 16384;

/// How a picture fills the box it's asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Fit {
    /// Scaled to cover the box, the centre kept: exactly the box's size.
    Cover,
    /// Scaled down to fit inside the box, the aspect kept; a picture that fits stays as it is.
    Contain,
}

/// The file a path names: absolute, or starting `~/` for `home`. A URL, a relative path and a
/// path with a NUL are no path, so a string a service took from outside can't name a file.
pub(crate) fn path_of(text: &str, home: Option<&Path>) -> Option<PathBuf> {
    if text.contains('\0') {
        return None;
    }
    if text.starts_with('/') {
        return Some(PathBuf::from(text));
    }
    let relative = text.strip_prefix("~/")?;
    (!relative.is_empty()).then(|| home.map(|home| home.join(relative)))?
}

/// The size a query asked for, `None` when it is no size or past [`MAX_SIDE`].
pub(crate) fn side_of(asked: i32) -> Option<u32> {
    u32::try_from(asked)
        .ok()
        .filter(|side| (1..=MAX_SIDE).contains(side))
}

/// [`decode_measured`] without the size of what was held.
#[cfg(test)]
pub(crate) fn decode(path: &Path, fit: Fit, width: u32, height: u32) -> Option<Pixels> {
    decode_measured(path, fit, width, height).0
}

/// The picture in the file at `path` as `width` by `height` pixels (`Fit::Cover`) or inside them
/// (`Fit::Contain`), premultiplied; `None` when the file is no PNG or JPEG, is too big, or
/// doesn't decode. The whole decoded picture is dropped before the result is returned, so one
/// call at a time keeps the peak at one picture. Also the bytes that picture took decoded (its
/// pixels at 4 bytes each; 0 when nothing was decoded), which `release::after` takes.
pub(crate) fn decode_measured(
    path: &Path,
    fit: Fit,
    width: u32,
    height: u32,
) -> (Option<Pixels>, u64) {
    let mut held = 0;
    let pixels = decode_into(path, fit, width, height, &mut held);
    (pixels, held)
}

fn decode_into(path: &Path, fit: Fit, width: u32, height: u32, held: &mut u64) -> Option<Pixels> {
    let data = read_regular(path, FILE_CAP)?;
    let mut decoder = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (source_width, source_height) = decoder.dimensions();
    if !few_enough_pixels(source_width, source_height) {
        return None;
    }
    *held = u64::from(source_width) * u64::from(source_height) * 4;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_ALLOC);
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let picture = DynamicImage::from_decoder(decoder).ok()?;
    // a picture stored sideways is fitted to the box turned the same way and rotated after, so the
    // rotation copies the small result, not the full decode
    let (width, height) = if turns(orientation) {
        (height, width)
    } else {
        (width, height)
    };
    let mut fitted = match fit {
        Fit::Cover => picture.resize_to_fill(width, height, FilterType::Triangle),
        Fit::Contain if picture.width() > width || picture.height() > height => {
            picture.thumbnail(width, height)
        }
        Fit::Contain => picture,
    };
    fitted.apply_orientation(orientation);
    premultiplied(fitted)
}

/// Whether the orientation swaps the picture's width and height.
fn turns(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

fn few_enough_pixels(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) <= MAX_PIXELS
}

fn premultiplied(picture: DynamicImage) -> Option<Pixels> {
    let mut rgba = picture.into_rgba8();
    for pixel in rgba.pixels_mut() {
        let [red, green, blue, alpha] = pixel.0;
        if alpha != u8::MAX {
            let premultiply = |channel: u8| {
                u8::try_from((u16::from(channel) * u16::from(alpha) + 127) / 255).unwrap_or(u8::MAX)
            };
            pixel.0 = [
                premultiply(red),
                premultiply(green),
                premultiply(blue),
                alpha,
            ];
        }
    }
    let (width, height) = rgba.dimensions();
    Pixels::new(width, height, rgba.as_raw())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn png(dir: &Path, name: &str, width: u32, height: u32, color: [u8; 4]) -> PathBuf {
        let path = dir.join(name);
        image::RgbaImage::from_pixel(width, height, image::Rgba(color))
            .save(&path)
            .unwrap();
        path
    }

    /// A PNG whose left half is red and right half blue.
    fn halves(dir: &Path, width: u32, height: u32) -> PathBuf {
        let path = dir.join("halves.png");
        image::RgbaImage::from_fn(width, height, |x, _| {
            if x < width / 2 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 255])
            }
        })
        .save(&path)
        .unwrap();
        path
    }

    fn rgba_at(pixels: &Pixels, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * pixels.width() + x) * 4) as usize;
        let mut out = [0; 4];
        out.copy_from_slice(&pixels.rgba()[at..at + 4]);
        out
    }

    /// Runs `work` on a thread and returns what it gave within a second: `None` when it hangs.
    fn within_a_second<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // the receiver is gone after a timeout
            drop(sent.send(work()));
        });
        received.recv_timeout(Duration::from_secs(1)).ok()
    }

    #[test]
    fn only_absolute_paths_and_the_home_directory_are_paths() {
        let home = Path::new("/home/someone");
        assert_eq!(
            path_of("/tmp/a.png", Some(home)),
            Some(PathBuf::from("/tmp/a.png"))
        );
        assert_eq!(
            path_of("~/Pictures/a.png", Some(home)),
            Some(PathBuf::from("/home/someone/Pictures/a.png"))
        );
        assert_eq!(path_of("~/Pictures/a.png", None), None, "no home to expand");
        for refused in [
            "file:///tmp/a.png",
            "https://example.org/a.png",
            "a.png",
            "./a.png",
            "~",
            "~/",
            "~user/a.png",
            "",
            "/tmp/a\0.png",
        ] {
            assert_eq!(path_of(refused, Some(home)), None, "{refused:?}");
        }
    }

    #[test]
    fn a_size_is_a_positive_number_up_to_the_cap() {
        assert_eq!(side_of(1), Some(1));
        assert_eq!(side_of(i32::try_from(MAX_SIDE).unwrap()), Some(MAX_SIDE));
        for refused in [0, -1, i32::try_from(MAX_SIDE).unwrap() + 1, i32::MAX] {
            assert_eq!(side_of(refused), None);
        }
    }

    #[test]
    fn a_large_jpeg_covers_the_box_exactly_and_is_contained_within_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wall.jpg");
        let file = std::fs::File::create(&path).unwrap();
        image::codecs::jpeg::JpegEncoder::new_with_quality(file, 80)
            .encode_image(&image::RgbImage::from_pixel(
                6000,
                4000,
                image::Rgb([200, 100, 50]),
            ))
            .unwrap();

        let (_, held) = decode_measured(&path, Fit::Cover, 3840, 2160);
        assert_eq!(held, 6000 * 4000 * 4, "what the decode held");
        assert_eq!(
            decode_measured(&path.with_extension("none"), Fit::Cover, 8, 8).1,
            0
        );

        let cover = decode(&path, Fit::Cover, 3840, 2160).unwrap();
        assert_eq!((cover.width(), cover.height()), (3840, 2160));
        let [red, green, blue, alpha] = rgba_at(&cover, 1920, 1080);
        assert!(red.abs_diff(200) < 6 && green.abs_diff(100) < 6 && blue.abs_diff(50) < 6);
        assert_eq!(alpha, 255);

        let contain = decode(&path, Fit::Contain, 3840, 2160).unwrap();
        assert_eq!((contain.width(), contain.height()), (3240, 2160));
    }

    #[test]
    fn cover_crops_the_centre_and_contain_never_enlarges() {
        let dir = tempfile::tempdir().unwrap();
        let path = halves(dir.path(), 400, 100);
        // a square box takes the middle: half of each colour, the edges are cut off
        let cover = decode(&path, Fit::Cover, 100, 100).unwrap();
        assert_eq!((cover.width(), cover.height()), (100, 100));
        assert_eq!(rgba_at(&cover, 5, 50), [255, 0, 0, 255]);
        assert_eq!(rgba_at(&cover, 95, 50), [0, 0, 255, 255]);

        let wide = decode(&path, Fit::Cover, 800, 200).unwrap();
        assert_eq!(
            (wide.width(), wide.height()),
            (800, 200),
            "upscaled to fill"
        );

        let small = decode(&path, Fit::Contain, 1000, 1000).unwrap();
        assert_eq!((small.width(), small.height()), (400, 100));
        let shrunk = decode(&path, Fit::Contain, 100, 100).unwrap();
        assert_eq!((shrunk.width(), shrunk.height()), (100, 25));
    }

    /// A JPEG of `width` by `height` stored with the EXIF orientation `tag`: the left half red, the
    /// right half blue.
    fn jpeg_with_orientation(path: &Path, width: u32, height: u32, tag: u8) {
        let mut bytes = Vec::new();
        let image = image::RgbImage::from_fn(width, height, |x, _| {
            if x < width / 2 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95)
            .encode_image(&image)
            .unwrap();
        // APP1: "Exif", a big-endian TIFF header and one entry, the orientation
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
        exif.extend([0, tag, 0, 0, 0, 0, 0, 0]);
        let length = u16::try_from(exif.len() + 2).unwrap();
        let mut segment = vec![0xff, 0xe1];
        segment.extend(length.to_be_bytes());
        segment.extend(exif);
        bytes.splice(2..2, segment);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_photo_stored_sideways_is_turned_upright() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        // stored 40 by 20, to be shown turned 90 degrees clockwise: 20 by 40, the red half on top
        jpeg_with_orientation(&path, 40, 20, 6);
        let contained = decode(&path, Fit::Contain, 100, 100).unwrap();
        assert_eq!((contained.width(), contained.height()), (20, 40));
        let [red, _, blue, _] = rgba_at(&contained, 10, 5);
        assert!(red > 200 && blue < 60, "red on top");
        let [red, _, blue, _] = rgba_at(&contained, 10, 35);
        assert!(blue > 200 && red < 60, "blue below");
        let covered = decode(&path, Fit::Cover, 10, 30).unwrap();
        assert_eq!((covered.width(), covered.height()), (10, 30));
        jpeg_with_orientation(&path, 40, 20, 1);
        let upright = decode(&path, Fit::Contain, 100, 100).unwrap();
        assert_eq!((upright.width(), upright.height()), (40, 20));
    }

    #[test]
    fn the_result_is_premultiplied() {
        let dir = tempfile::tempdir().unwrap();
        let path = png(dir.path(), "a.png", 4, 4, [255, 0, 0, 128]);
        let pixels = decode(&path, Fit::Contain, 4, 4).unwrap();
        assert_eq!(rgba_at(&pixels, 0, 0), [128, 0, 0, 128]);
    }

    #[test]
    fn a_file_that_is_no_picture_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("a.png");
        std::fs::write(&text, b"not a picture").unwrap();
        assert!(decode(&text, Fit::Cover, 8, 8).is_none());
        assert!(decode(&dir.path().join("none.png"), Fit::Cover, 8, 8).is_none());
        assert!(
            decode(dir.path(), Fit::Cover, 8, 8).is_none(),
            "a directory"
        );
    }

    #[test]
    fn a_fifo_and_a_device_are_refused_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe.png");
        atria_pictures::files::fifo(&pipe).unwrap();
        assert_eq!(
            within_a_second(move || decode(&pipe, Fit::Cover, 8, 8)),
            Some(None)
        );
        let device = dir.path().join("zero.png");
        std::os::unix::fs::symlink("/dev/zero", &device).unwrap();
        assert_eq!(
            within_a_second(move || decode(&device, Fit::Cover, 8, 8)),
            Some(None)
        );
    }

    #[test]
    fn a_symlink_to_a_picture_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = png(dir.path(), "real.png", 4, 4, [0, 255, 0, 255]);
        let link = dir.path().join("link.png");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(decode(&link, Fit::Contain, 4, 4).is_some());
    }

    #[test]
    fn a_file_over_the_cap_is_refused_unread() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.png");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(FILE_CAP + 1)
            .unwrap();
        assert!(decode(&path, Fit::Cover, 8, 8).is_none());
    }

    /// A PNG header that claims `width` by `height` and has no image data: the dimensions are
    /// read before anything is allocated for them.
    fn header_only_png(width: u32, height: u32) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = u32::MAX;
            for &byte in bytes {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        let mut header = b"IHDR".to_vec();
        header.extend(width.to_be_bytes());
        header.extend(height.to_be_bytes());
        header.extend([8, 6, 0, 0, 0]);
        let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
        file.extend(13u32.to_be_bytes());
        file.extend(&header);
        file.extend(crc32(&header).to_be_bytes());
        file
    }

    #[test]
    fn a_picture_past_the_megapixel_limit_is_refused_before_it_is_decoded() {
        assert!(few_enough_pixels(9000, 7000));
        assert!(few_enough_pixels(8000, 8000));
        assert!(!few_enough_pixels(9000, 8000));
        assert!(!few_enough_pixels(u32::MAX, u32::MAX), "no overflow");
        let dir = tempfile::tempdir().unwrap();
        let bomb = dir.path().join("bomb.png");
        std::fs::write(&bomb, header_only_png(9000, 8000)).unwrap();
        assert_eq!(
            within_a_second(move || decode(&bomb, Fit::Cover, 8, 8)),
            Some(None)
        );
    }
}
