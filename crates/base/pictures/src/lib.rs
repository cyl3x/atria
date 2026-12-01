//! Pictures from files nobody vetted, as pixels. The icon theme and the services that take a path
//! from outside share these rules.
//!
//! - A file is read only when it is a regular file under a size cap, never waiting on a FIFO or
//!   opening a device ([`files`]).
//! - An SVG links no file or data URL, is never gunzipped and carries no DTD or flood of nodes.
//! - A raster decodes within limits on width, height and allocation.
//!
//! It owns no cache and no thread: callers run it on the blocking pool.

pub mod files;

use std::path::{Path, PathBuf};

use atria_core::Pixels;
use image::ImageDecoder as _;
use percent_encoding::percent_decode_str;

use files::{RASTER_CAP, SVG_CAP, read_regular};

/// The longest side of a decoded picture or a rendered SVG, and the widest raster accepted.
const MAX_SIDE: u32 = 4096;
/// The most XML nodes an SVG may have.
const MAX_NODES: u32 = 100_000;
/// What decoding a raster picture may allocate.
const MAX_ALLOC: u64 = 64 << 20;

/// The file a name or a `file://` URL names: an absolute path, or a URL's path percent-decoded;
/// `None` for anything else (a theme name, a relative path, another scheme, a URL with a host
/// other than `localhost`, a query, a fragment, a NUL or a path that isn't UTF-8).
pub fn file_path(name: &str) -> Option<PathBuf> {
    if let Some(rest) = name.strip_prefix("file://") {
        let path = rest.strip_prefix("localhost").unwrap_or(rest);
        if !path.starts_with('/') || path.contains(['?', '#']) {
            return None;
        }
        let decoded = percent_decode_str(path).decode_utf8().ok()?;
        return (!decoded.contains('\0')).then(|| PathBuf::from(decoded.as_ref()));
    }
    name.starts_with('/').then(|| PathBuf::from(name))
}

/// The picture a path or a `file://` URL names, at `size` pixels ([`decoded`]); `None` when `name`
/// is neither (see [`file_path`]) or its file doesn't decode.
pub fn load(name: &str, size: u32) -> Option<Pixels> {
    decoded(&file_path(name)?, size)
}

/// The picture at `path`, an SVG (by its extension) or a PNG or JPEG, at `size` pixels: a
/// vector drawing fits `size` square, a raster is shrunk to fit it and never enlarged.
/// `None` when the file is no regular file, is over its cap ([`SVG_CAP`], [`RASTER_CAP`]), or
/// doesn't decode within the limits. Blocks on file I/O and decoding: call it from the blocking
/// pool.
pub fn decoded(path: &Path, size: u32) -> Option<Pixels> {
    let decoded = if path.extension().is_some_and(|extension| extension == "svg") {
        svg(path, size)
    } else {
        raster(path, size)
    };
    if decoded.is_none() {
        tracing::debug!(path = %path.display(), "an icon that doesn't decode");
    }
    decoded
}

/// An SVG rendered to fit `size` pixels square, premultiplied.
#[expect(
    clippy::cast_precision_loss,
    reason = "icon sizes are a few hundred pixels, exact in f32"
)]
fn svg(path: &Path, size: u32) -> Option<Pixels> {
    let data = read_regular(path, SVG_CAP)?;
    // parsed from text here, not by `Tree::from_data`, which gunzips without a limit
    let text = std::str::from_utf8(&data).ok()?;
    let mut options = resvg::usvg::Options::default();
    // the default resolver reads any path the SVG names, without a type or size check
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    // a data URL can hold an SVG, which may be gzip and inflates without a limit, or a raster that
    // resvg decodes without the caps above (Slint's `svg` feature turns its raster images on)
    options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
    // icons need no DTD, so no entity expansion
    let document = resvg::usvg::roxmltree::Document::parse_with_options(
        text,
        resvg::usvg::roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES,
            ..Default::default()
        },
    )
    .ok()?;
    let tree = resvg::usvg::Tree::from_xmltree(&document, &options).ok()?;
    let natural = tree.size();
    let scale = size as f32 / natural.width().max(natural.height());
    let width = whole(natural.width() * scale);
    let height = whole(natural.height() * scale);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Pixels::new(width, height, pixmap.data())
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "at most MAX_SIDE pixels, exact in f32"
)]
fn whole(value: f32) -> u32 {
    value.ceil().clamp(1.0, MAX_SIDE as f32) as u32
}

/// A PNG or JPEG, shrunk to fit `size` pixels square when it's larger and turned upright by its
/// EXIF orientation, premultiplied.
fn raster(path: &Path, size: u32) -> Option<Pixels> {
    let data = read_regular(path, RASTER_CAP)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    // `decode` would skip the orientation, and `into_decoder` skips its allocation check
    let mut source = reader.into_decoder().ok()?;
    if source.total_bytes() > MAX_ALLOC {
        return None;
    }
    let orientation = source
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let decoded = image::DynamicImage::from_decoder(source).ok()?;
    let mut fitted = if decoded.width() > size || decoded.height() > size {
        decoded.thumbnail(size, size)
    } else {
        decoded
    };
    // after the shrink, so a quarter turn copies the small image
    fitted.apply_orientation(orientation);
    let rgba = fitted.into_rgba8();
    let (width, height) = rgba.dimensions();
    Pixels::from_straight_alpha(width, height, rgba.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use files::fifo;
    use std::assert_matches;

    #[test]
    fn file_urls_and_paths_are_files() {
        assert_eq!(
            file_path("file:///tmp/a%20b.png"),
            Some(PathBuf::from("/tmp/a b.png"))
        );
        assert_eq!(file_path("/tmp/x.svg"), Some(PathBuf::from("/tmp/x.svg")));
        assert_eq!(file_path("folder"), None);
        assert_eq!(file_path("a/b.png"), None);
        assert_eq!(
            file_path("file://localhost/tmp/a.png"),
            Some(PathBuf::from("/tmp/a.png"))
        );
        assert_eq!(
            file_path("file:///tmp/%zz%41.png"),
            Some(PathBuf::from("/tmp/%zzA.png"))
        );
    }

    #[test]
    fn file_urls_that_are_not_local_absolute_paths_are_refused() {
        for refused in [
            "file://",
            "file://tmp/a.png",
            "file://relative",
            "file://remote.example/tmp/a.png",
            "file://localhostile/tmp/a.png",
            "file://localhost",
            "file:///tmp/a.png?size=big",
            "file:///tmp/a.png#frag",
            "file:///tmp/a%00b.png",
            "file:///tmp/%ff.png",
        ] {
            assert_eq!(file_path(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn pictures_decode_and_shrink_to_fit() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("big.png");
        image::RgbaImage::from_pixel(200, 100, image::Rgba([255, 0, 0, 128]))
            .save(&png)
            .unwrap();
        let pixels = raster(&png, 64).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (64, 32));
        // premultiplied: half the red at half the alpha
        assert_eq!(pixels.rgba().get(..4), Some(&[128, 0, 0, 128][..]));

        let svg_path = dir.path().join("icon.svg");
        std::fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#00f"/></svg>"##,
        )
        .unwrap();
        let pixels = svg(&svg_path, 64).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (64, 32));
        assert_eq!(pixels.rgba().get(..4), Some(&[0, 0, 255, 255][..]));
    }

    /// A 2x1 JPEG whose EXIF says it is stored sideways (orientation 6): shown upright it is 1x2.
    fn sideways_jpeg() -> Vec<u8> {
        use image::ImageEncoder as _;
        // a little-endian TIFF header and one IFD entry: tag 0x0112 (orientation), SHORT, value 6
        let exif = vec![
            0x49, 0x49, 0x2a, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0,
            0, 0,
        ];
        let mut out = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut out);
        encoder.set_exif_metadata(exif).unwrap();
        encoder
            .write_image(&[200; 6], 2, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        out
    }

    #[test]
    fn a_jpeg_is_turned_upright_by_its_exif_orientation() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("photo.jpg");
        std::fs::write(&file, sideways_jpeg()).unwrap();
        let pixels = raster(&file, 64).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (1, 2));
    }

    #[test]
    fn a_picture_premultiplies_as_pixels_from_straight_alpha_does() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([128, 0, 0, 3]))
            .save(&png)
            .unwrap();
        let expected = Pixels::from_straight_alpha(1, 1, vec![128, 0, 0, 3]).unwrap();
        assert_eq!(raster(&png, 8).unwrap(), expected);
    }

    /// Runs `work` on a thread and returns what it gave within a second: `None` when it hangs.
    fn within_a_second<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // the receiver is gone after a timeout
            drop(sent.send(work()));
        });
        received
            .recv_timeout(std::time::Duration::from_secs(1))
            .ok()
    }

    #[test]
    fn a_fifo_is_no_picture_and_nothing_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["x.png", "y.svg"] {
            let path = dir.path().join(name);
            fifo(&path).unwrap();
            let name = path.display().to_string();
            assert_eq!(within_a_second(move || load(&name, 32)), Some(None));
        }
    }

    #[test]
    fn a_symlink_to_a_device_is_no_picture() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("z.svg");
        std::os::unix::fs::symlink("/dev/zero", &path).unwrap();
        let name = path.display().to_string();
        assert_eq!(within_a_second(move || load(&name, 32)), Some(None));
    }

    #[test]
    fn an_svg_loads_no_file_it_links() {
        let dir = tempfile::tempdir().unwrap();
        let linked = dir.path().join("linked.svg");
        std::fs::write(
            &linked,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#f00"/></svg>"##,
        )
        .unwrap();
        let pipe = dir.path().join("pipe");
        fifo(&pipe).unwrap();
        let page = |target: &Path| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="8" height="8"><image xlink:href="{}" width="8" height="8"/></svg>"#,
                target.display()
            )
        };
        let file = dir.path().join("a.svg");
        std::fs::write(&file, page(&linked)).unwrap();
        let pixels = svg(&file, 8).unwrap();
        assert!(pixels.rgba().iter().all(|byte| *byte == 0), "nothing drawn");

        std::fs::write(&file, page(&pipe)).unwrap();
        assert!(within_a_second(move || svg(&file, 8)).is_some(), "no wait");
    }

    fn wrapping(href: &str) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="8" height="8"><image xlink:href="{href}" width="8" height="8"/></svg>"#
        )
    }

    fn blue_svg() -> &'static str {
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#00f"/></svg>"##
    }

    fn gzipped(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn svgs_in_data_urls_are_not_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.svg");
        let plain = base64_of(blue_svg().as_bytes());
        let zipped = base64_of(&gzipped(blue_svg().as_bytes()));
        for href in [
            format!("data:image/svg+xml;base64,{plain}"),
            format!("data:image/svg+xml;base64,{zipped}"),
            format!("data:text/plain;base64,{plain}"),
        ] {
            std::fs::write(&file, wrapping(&href)).unwrap();
            let pixels = svg(&file, 8).unwrap();
            assert!(pixels.rgba().iter().all(|byte| *byte == 0), "{href}");
        }
    }

    #[test]
    fn gzip_data_is_no_svg() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.svg");
        std::fs::write(&file, gzipped(blue_svg().as_bytes())).unwrap();
        assert!(svg(&file, 8).is_none());
        // a few KiB that inflate far past the cap
        let bomb = gzipped(&vec![b' '; 64 << 20]);
        assert!(bomb.len() < 128 << 10, "{}", bomb.len());
        std::fs::write(&file, bomb).unwrap();
        assert!(svg(&file, 8).is_none());
    }

    #[test]
    fn a_doctype_and_a_flood_of_nodes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.svg");
        std::fs::write(
            &file,
            r##"<!DOCTYPE svg [<!ENTITY c "#00f">]><svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="&c;"/></svg>"##,
        )
        .unwrap();
        assert!(svg(&file, 8).is_none());
        let flood = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{}</svg>"#,
            "<g/>".repeat(200_000)
        );
        std::fs::write(&file, flood).unwrap();
        assert!(svg(&file, 8).is_none());
    }

    fn base64_of(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let [a, b, c] = [0, 1, 2].map(|i| chunk.get(i).copied().unwrap_or(0));
            let group = u32::from(a) << 16 | u32::from(b) << 8 | u32::from(c);
            for index in 0..4 {
                if index <= chunk.len() {
                    let value = usize::try_from(group >> (18 - 6 * index) & 63).unwrap();
                    out.push(char::from(TABLE[value]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// A PNG header that claims `width` by `height` of 16-bit RGBA and has no image data.
    fn header_only_png(width: u32, height: u32) -> Vec<u8> {
        let mut header = b"IHDR".to_vec();
        header.extend(width.to_be_bytes());
        header.extend(height.to_be_bytes());
        header.extend([16, 6, 0, 0, 0]);
        let mut crc = u32::MAX;
        for &byte in &header {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
        file.extend(13u32.to_be_bytes());
        file.extend(&header);
        file.extend((!crc).to_be_bytes());
        file
    }

    #[test]
    fn a_header_that_claims_more_than_the_allocation_cap_is_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let bomb = dir.path().join("bomb.png");
        // 4096 by 4096 at 8 bytes a pixel: within the side limit, twice the allocation cap
        std::fs::write(&bomb, header_only_png(MAX_SIDE, MAX_SIDE)).unwrap();

        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || drop(sent.send(decoded(&bomb, 32))));
        let answer = received.recv_timeout(std::time::Duration::from_secs(1));
        assert_matches!(answer, Ok(None));
    }

    #[test]
    fn a_raster_beyond_the_limits_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let wide = dir.path().join("wide.png");
        image::RgbaImage::from_pixel(MAX_SIDE + 1, 2, image::Rgba([0, 0, 0, 255]))
            .save(&wide)
            .unwrap();
        assert!(raster(&wide, 32).is_none());
        let fine = dir.path().join("fine.png");
        image::RgbaImage::from_pixel(MAX_SIDE, 2, image::Rgba([0, 0, 0, 255]))
            .save(&fine)
            .unwrap();
        assert!(raster(&fine, 32).is_some());
    }
}
