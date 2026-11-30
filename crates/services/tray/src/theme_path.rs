//! Finding an icon name in an item's `IconThemePath`, a directory the application ships its own
//! icons in. It owns the search; the files are decoded by `atria_pictures`. The directory and what
//! is in it come from another program: no `icon-theme.cache` is read, each listing is capped, and
//! only entries that are directories (not links to them) are descended into.

use std::path::{Path, PathBuf};

use atria_core::Pixels;

/// The most entries read from one directory.
const MAX_ENTRIES: usize = 64;

/// The picture `name` names in `dir`: `<dir>/hicolor/<size>/<context>/<name>.{png,svg}` with
/// `size` first, then `scalable`, then the closest, and then `<dir>/<name>.{png,svg}`. `None` when there is none, or
/// `name` isn't a plain file name. Blocks on file I/O: call it from the blocking pool.
pub(crate) fn find(dir: &Path, name: &str, size: u32) -> Option<Pixels> {
    if name.is_empty() || name.contains(['/', '\0']) || name.starts_with('.') {
        return None;
    }
    let hicolor = dir.join("hicolor");
    for sized in sizes(&hicolor, size) {
        for context in subdirectories(&sized) {
            if let Some(pixels) = load(&context, name, size) {
                return Some(pixels);
            }
        }
    }
    load(dir, name, size)
}

fn load(dir: &Path, name: &str, size: u32) -> Option<Pixels> {
    ["png", "svg"].into_iter().find_map(|extension| {
        atria_pictures::decoded(&dir.join(format!("{name}.{extension}")), size)
    })
}

/// The directories in `dir` (at most [`MAX_ENTRIES`] entries read).
fn subdirectories(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .take(MAX_ENTRIES)
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

/// The size directories of `hicolor`, the exact size first, then `scalable`, then the rest by
/// how far they are from `size`. A directory that is no `<n>x<n>` or `scalable` is skipped.
fn sizes(hicolor: &Path, size: u32) -> Vec<PathBuf> {
    let mut ranked: Vec<(u32, PathBuf)> = subdirectories(hicolor)
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?;
            let rank = if name == "scalable" {
                1
            } else {
                let (width, height) = name.split_once('x')?;
                let edge: u32 = width.parse().ok()?;
                if height.parse::<u32>().ok()? != edge {
                    return None;
                }
                match edge.abs_diff(size) {
                    0 => 0,
                    gap => gap.saturating_add(1),
                }
            };
            Some((rank, path))
        })
        .collect();
    ranked.sort();
    ranked.into_iter().map(|(_, path)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-pixel PNG of `color` at `path`.
    fn write_png(path: &Path, color: [u8; 4]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&color).unwrap();
        writer.finish().unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn found(dir: &Path, name: &str, size: u32) -> Option<Vec<u8>> {
        find(dir, name, size).map(|pixels| pixels.rgba().to_vec())
    }

    #[test]
    fn a_name_that_is_not_a_plain_file_name_finds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let red = [255, 0, 0, 255];
        write_png(&dir.path().join("sub/icon.png"), red);
        write_png(&dir.path().join(".png"), red);
        write_png(&dir.path().join(".hidden.png"), red);
        write_png(&dir.path().join("plain.png"), red);
        for name in ["sub/icon", "", ".hidden", "../icon", "a\0b"] {
            assert_eq!(found(dir.path(), name, 16), None, "{name:?}");
        }
        assert_eq!(found(dir.path(), "plain", 16), Some(red.to_vec()));
    }

    #[test]
    fn the_exact_size_comes_first_then_scalable_then_the_nearest() {
        let dir = tempfile::tempdir().unwrap();
        let hicolor = dir.path().join("hicolor");
        let color = |value| [value, 0, 0, 255];
        write_png(&hicolor.join("64x64/apps/icon.png"), color(64));
        write_png(&hicolor.join("scalable/apps/icon.png"), color(1));
        write_png(&hicolor.join("32x32/apps/icon.png"), color(32));
        write_png(&hicolor.join("not-a-size/apps/icon.png"), color(9));
        write_png(&hicolor.join("16x32/apps/icon.png"), color(8));
        write_png(&dir.path().join("icon.png"), color(7));

        assert_eq!(found(dir.path(), "icon", 64), Some(color(64).to_vec()));
        assert_eq!(found(dir.path(), "icon", 48), Some(color(1).to_vec()));
        std::fs::remove_dir_all(hicolor.join("scalable")).unwrap();
        assert_eq!(found(dir.path(), "icon", 24), Some(color(32).to_vec()));
        assert_eq!(found(dir.path(), "icon", 60), Some(color(64).to_vec()));
        std::fs::remove_dir_all(hicolor.join("32x32")).unwrap();
        std::fs::remove_dir_all(hicolor.join("64x64")).unwrap();
        assert_eq!(found(dir.path(), "icon", 32), Some(color(7).to_vec()));
    }
}
