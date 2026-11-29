//! The themes a theme inherits from, at every depth: the lookup of `freedesktop-icons` follows
//! `Inherits` one level.

use std::collections::{HashMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use atria_pictures::files::read_regular_text;

/// The most themes one walk visits; a hostile `Inherits` chain stops here.
const WALK_CAP: usize = 64;

/// The size cap of an `index.theme`.
const INDEX_CAP: u64 = 256 << 10;

/// The themes a theme inherits from.
#[derive(Debug)]
pub(crate) struct Ancestors {
    /// By distance: the parents, their parents, and so on. Each installed theme appears once, and
    /// `hicolor`, which the lookup always ends in, not at all.
    pub(crate) levels: Vec<Vec<String>>,
    names: HashSet<String>,
}

impl Ancestors {
    /// Whether `path` lies in the theme or one of its ancestors.
    pub(crate) fn contain(&self, path: &Path) -> bool {
        path.components().any(|part| {
            part.as_os_str()
                .to_str()
                .is_some_and(|name| self.names.contains(name))
        })
    }
}

/// The ancestors of `theme`, read once per process like the icon directories of the lookup.
pub(crate) fn ancestors(theme: &str) -> Arc<Ancestors> {
    static KNOWN: Mutex<Option<HashMap<String, Arc<Ancestors>>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let entry = known
        .get_or_insert_default()
        .entry(theme.to_owned())
        .or_insert_with(|| Arc::new(walk(theme)));
    Arc::clone(entry)
}

fn walk(theme: &str) -> Ancestors {
    let directories = icon_directories();
    let mut seen: HashSet<String> = HashSet::from([theme.to_owned(), "hicolor".to_owned()]);
    let mut levels = Vec::new();
    let mut frontier = vec![theme.to_owned()];
    while !frontier.is_empty() && seen.len() < WALK_CAP {
        let next: Vec<String> = frontier
            .iter()
            .flat_map(|name| parents(&directories, name))
            .filter(|name| installed(&directories, name) && seen.insert(name.clone()))
            .collect();
        if !next.is_empty() {
            levels.push(next.clone());
        }
        frontier = next;
    }
    seen.remove("hicolor");
    Ancestors {
        levels,
        names: seen,
    }
}

/// The directories theme directories are in, as `freedesktop-icons` reads them.
fn icon_directories() -> Vec<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let data_home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(home.as_ref()?.join(".local/share")));
    let data_dirs = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    let mut directories: Vec<PathBuf> = data_dirs
        .split(':')
        .map(|dir| PathBuf::from(dir).join("icons"))
        .collect();
    directories.extend(data_home.map(|path| path.join("icons")));
    directories.extend(home.map(|path| path.join(".icons")));
    directories
}

/// Whether a theme of this name has an `index.theme`: a theme that isn't installed adds nothing to
/// the lookup, which falls back to hicolor for it.
fn installed(directories: &[PathBuf], theme: &str) -> bool {
    directories
        .iter()
        .any(|directory| directory.join(theme).join("index.theme").is_file())
}

/// The names `Inherits` lists in the theme's `index.theme`, in any of the directories.
fn parents(directories: &[PathBuf], theme: &str) -> Vec<String> {
    directories
        .iter()
        .filter_map(|directory| {
            read_regular_text(&directory.join(theme).join("index.theme"), INDEX_CAP)
        })
        .flat_map(|index| inherits(&index))
        .collect()
}

/// The names of the `Inherits` key of the `[Icon Theme]` group.
fn inherits(index: &str) -> Vec<String> {
    let mut in_group = false;
    for line in index.lines().map(str::trim) {
        if line.starts_with('[') {
            in_group = line == "[Icon Theme]";
        } else if in_group
            && let Some(value) = line.strip_prefix("Inherits")
            && let Some(value) = value.trim_start().strip_prefix('=')
        {
            return value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty() && !name.contains(['/', '\0']))
                .map(str::to_owned)
                .collect();
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_inherits_key_of_the_theme_group_is_read() {
        let index = "[Other]\nInherits=no\n[Icon Theme]\nName=x\nInherits = a, b/c ,,d\n";
        assert_eq!(inherits(index), ["a", "d"]);
        assert_eq!(inherits("[Icon Theme]\nName=x\n"), [] as [&str; 0]);
    }
}
