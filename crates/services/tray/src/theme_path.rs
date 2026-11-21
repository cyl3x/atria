//! Finding an icon name in an item's `IconThemePath`, a directory the application ships its own
//! icons in. It owns the search; the files are decoded by `atria_pictures`. The directory and what
//! is in it come from another program: no `icon-theme.cache` is read, each listing is capped, and
//! only entries that are directories (not links to them) are descended into.

use std::path::{Path, PathBuf};

use atria_core::Pixels;

/// The most entries read from one directory.
const MAX_ENTRIES: usize = 64;

/// The picture `name` names in `dir`: `<dir>/hicolor/<size>/<context>/<name>.{png,svg}` with the
/// size closest to `size` first, then `<dir>/<name>.{png,svg}`. `None` when there is none, or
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
