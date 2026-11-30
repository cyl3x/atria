//! An application's icon name from its id, through the desktop entries. Used on the blocking pool;
//! nothing is read until the first call, and what a call reads is kept until the applications
//! directories change.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use atria_pictures::files::{ENTRY_CAP, read_regular_text};

/// The longest file name Linux allows.
const NAME_MAX: usize = 255;

/// How many ids' answers are kept; a full table starts over, as the icon cache does.
const MAX_KEPT_IDS: usize = 512;

/// Each directory's resolved path and modification time. A NixOS profile switch points a directory
/// at another store path whose modification time is the same, so the path is part of it.
type Signature = Vec<(Option<PathBuf>, Option<SystemTime>)>;

/// What the desktop entries say about application ids: the answers given so far, and the
/// `StartupWMClass` index once an id needed it.
#[derive(Debug)]
pub(crate) struct Resolver {
    /// The `applications` directories, in precedence order.
    directories: Vec<PathBuf>,
    /// The directories as they were last seen; `None` before the first call.
    seen: Option<Signature>,
    /// The `Icon=` of each id's entry; `None` when it has no entry or the entry no icon.
    icons: HashMap<String, Option<String>>,
    /// The `Icon=` of each entry by its lower-cased `StartupWMClass`; built on the first id
    /// without an entry of its name.
    classes: Option<Arc<HashMap<String, String>>>,
}

impl Resolver {
    pub(crate) fn new(directories: Vec<PathBuf>) -> Self {
        Self {
            directories,
            seen: None,
            icons: HashMap::new(),
            classes: None,
        }
    }

    /// The `applications` directories of the environment: `$XDG_DATA_HOME` (default
    /// `$HOME/.local/share`), then each of `$XDG_DATA_DIRS` (default
    /// `/usr/local/share:/usr/share`).
    /// Reads the variables, no file.
    pub(crate) fn directories_from(var: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
        let absolute = |value: Option<String>| value.filter(|value| value.starts_with('/'));
        let home = absolute(var("XDG_DATA_HOME")).or_else(|| {
            absolute(var("HOME")).map(|home| format!("{}/.local/share", home.trim_end_matches('/')))
        });
        let system = var("XDG_DATA_DIRS")
            .filter(|dirs| !dirs.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
        home.into_iter()
            .chain(
                system
                    .split(':')
                    .filter(|dir| dir.starts_with('/'))
                    .map(str::to_owned),
            )
            .map(|dir| PathBuf::from(dir).join("applications"))
            .collect()
    }

    /// The `applications` directories and the answer for `id`, when it is kept: `Ok` with the
    /// answer, `Err` with what [`icon_of`] needs to find it. Reads no desktop entry, so
    /// it can run under the lock.
    fn cached(&mut self, id: &str) -> Result<Option<String>, Miss> {
        self.forget_if_changed();
        match self.icons.get(id) {
            Some(known) => Ok(known.clone()),
            None => Err(Miss {
                directories: self.directories.clone(),
                seen: self.seen.clone(),
                classes: self.classes.clone(),
            }),
        }
    }

    /// Drops what was read when a directory's resolved path or modification time differs from the
    /// last call's.
    fn forget_if_changed(&mut self) {
        let now: Signature = self
            .directories
            .iter()
            .map(|dir| {
                (
                    fs::canonicalize(dir).ok(),
                    fs::metadata(dir).and_then(|meta| meta.modified()).ok(),
                )
            })
            .collect();
        if self.seen.as_ref() != Some(&now) {
            self.icons.clear();
            self.classes = None;
            self.seen = Some(now);
        }
    }

    /// Keeps `found` for `id` unless the directories changed since `miss` was taken.
    fn remember(&mut self, miss: Miss, id: &str, found: Option<String>) {
        if self.seen != miss.seen {
            return;
        }
        if miss.classes.is_some() {
            self.classes = miss.classes;
        }
        if self.icons.len() >= MAX_KEPT_IDS {
            self.icons.clear();
        }
        self.icons.insert(id.to_owned(), found);
    }
}

/// What a lookup that missed the cache needs, taken under the lock and used outside it.
#[derive(Debug)]
pub(crate) struct Miss {
    directories: Vec<PathBuf>,
    seen: Option<Signature>,
    classes: Option<Arc<HashMap<String, String>>>,
}

/// The `Icon=` of the desktop entry of application `id`, if it has one: the entry named after it
/// (also lower-cased), else the one whose `StartupWMClass` equals it in any case. The files are
/// read without the lock held, so a slow disk never queues other lookups behind it.
pub(crate) fn icon_of(resolver: &Mutex<Resolver>, id: &str) -> Option<String> {
    let mut miss = {
        let mut resolver = resolver.lock().unwrap_or_else(PoisonError::into_inner);
        match resolver.cached(id) {
            Ok(known) => return known,
            Err(miss) => miss,
        }
    };
    let mut found = named(&miss.directories, id);
    if found.is_none() {
        let classes = Arc::clone(
            miss.classes
                .get_or_insert_with(|| Arc::new(classes(&miss.directories))),
        );
        found = classes.get(&id.to_lowercase()).cloned();
    }
    resolver
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remember(miss, id, found.clone());
    found
}

/// Whether `id` can be the name of a desktop entry file: no `/` or NUL, and a file name that
/// fits.
fn is_file_name(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '\0']) && id.len() + ".desktop".len() <= NAME_MAX
}

/// How deep below `applications/` entries are looked for.
const DEPTH: usize = 8;

/// The `Icon=` of the entry file named after `id`, or `id` lower-cased. An entry in a
/// subdirectory has the id of its path with `/` turned into `-`.
fn named(directories: &[PathBuf], id: &str) -> Option<String> {
    if !is_file_name(id) {
        return None;
    }
    let lower = id.to_lowercase();
    let names = if lower == id {
        vec![id]
    } else {
        vec![id, lower.as_str()]
    };
    names.into_iter().find_map(|name| {
        directories.iter().find_map(|dir| {
            let path = locate(dir, &format!("{name}.desktop"))?;
            entry(&read_regular_text(&path, ENTRY_CAP)?)?.icon
        })
    })
}

/// Where the file of desktop file id `id` is below `root`: the id as a file name, or with some of
/// its `-` read as `/`.
fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    let direct = root.join(id);
    if fs::metadata(&direct).is_ok_and(|metadata| metadata.is_file()) {
        return Some(direct);
    }
    id.match_indices('-').find_map(|(position, _)| {
        let (head, rest) = id.split_at_checked(position)?;
        let tail = rest.strip_prefix('-')?;
        // `.` and `..` are no directory names of an id: a head of dots would climb out of the root
        if matches!(head, "" | "." | "..") || tail.is_empty() {
            return None;
        }
        let directory = root.join(head);
        fs::metadata(&directory)
            .is_ok_and(|metadata| metadata.is_dir())
            .then(|| locate(&directory, tail))
            .flatten()
    })
}

/// The `Icon=` of every entry that has a `StartupWMClass`, by that class lower-cased; the first
/// directory to name a class wins.
fn classes(directories: &[PathBuf]) -> HashMap<String, String> {
    let mut classes = HashMap::new();
    for dir in directories {
        collect_classes(dir, 0, &mut classes);
    }
    classes
}

fn collect_classes(dir: &Path, depth: usize, classes: &mut HashMap<String, String>) {
    let Ok(files) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = files
        .filter_map(Result::ok)
        .map(|file| file.path())
        .collect();
    paths.sort();
    for path in paths {
        if fs::metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
            if depth < DEPTH {
                collect_classes(&path, depth + 1, classes);
            }
        } else if path.extension().is_some_and(|ext| ext == "desktop")
            && let Some(Entry {
                icon: Some(icon),
                class: Some(class),
            }) = read_regular_text(&path, ENTRY_CAP).and_then(|text| entry(&text))
        {
            classes.entry(class.to_lowercase()).or_insert(icon);
        }
    }
}

/// The keys of a desktop entry that matter here.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    icon: Option<String>,
    class: Option<String>,
}

/// `Icon` and `StartupWMClass` from the `[Desktop Entry]` group; `None` without one.
fn entry(text: &str) -> Option<Entry> {
    let mut in_group = false;
    let mut found = false;
    let mut entry = Entry {
        icon: None,
        class: None,
    };
    for line in text.lines().map(str::trim) {
        if let Some(group) = line.strip_prefix('[') {
            in_group = group.trim_end_matches(']') == "Desktop Entry";
            found |= in_group;
        } else if in_group {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "Icon" if !value.is_empty() => entry.icon = Some(value.to_owned()),
                "StartupWMClass" if !value.is_empty() => entry.class = Some(value.to_owned()),
                _ => {}
            }
        }
    }
    found.then_some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, text: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(file), text).unwrap();
    }

    fn resolver(dir: &tempfile::TempDir) -> Mutex<Resolver> {
        Mutex::new(Resolver::new(vec![dir.path().join("applications")]))
    }

    #[test]
    fn an_entry_gives_its_icon_and_the_other_groups_are_ignored() {
        let text = "[Desktop Entry]\nName=A\nIcon = a-icon\nStartupWMClass=AClass\n\
                    [Desktop Action x]\nIcon=other\n";
        assert_eq!(
            entry(text),
            Some(Entry {
                icon: Some("a-icon".into()),
                class: Some("AClass".into())
            })
        );
        assert_eq!(entry("Icon=x\n"), None);
    }

    #[test]
    fn the_environment_names_the_directories_in_order() {
        let env = |name: &str| match name {
            "XDG_DATA_HOME" => Some("/home/u/data".to_owned()),
            "XDG_DATA_DIRS" => Some("/a:relative:/b".to_owned()),
            _ => None,
        };
        assert_eq!(
            Resolver::directories_from(env),
            [
                PathBuf::from("/home/u/data/applications"),
                PathBuf::from("/a/applications"),
                PathBuf::from("/b/applications")
            ]
        );
        let home = |name: &str| (name == "HOME").then(|| "/home/u".to_owned());
        assert_eq!(
            Resolver::directories_from(home),
            [
                PathBuf::from("/home/u/.local/share/applications"),
                PathBuf::from("/usr/local/share/applications"),
                PathBuf::from("/usr/share/applications")
            ]
        );
    }

    #[test]
    fn the_exact_name_beats_the_lower_case_which_beats_the_class() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        write(&apps, "Foo.desktop", "[Desktop Entry]\nIcon=exact\n");
        write(&apps, "foo.desktop", "[Desktop Entry]\nIcon=lower\n");
        write(&apps, "bar.desktop", "[Desktop Entry]\nIcon=bar-lower\n");
        write(
            &apps,
            "other.desktop",
            "[Desktop Entry]\nIcon=by-class\nStartupWMClass=Baz\n",
        );
        let resolver = resolver(&dir);
        assert_eq!(icon_of(&resolver, "Foo").as_deref(), Some("exact"));
        assert_eq!(icon_of(&resolver, "foo").as_deref(), Some("lower"));
        assert_eq!(icon_of(&resolver, "Bar").as_deref(), Some("bar-lower"));
        assert_eq!(icon_of(&resolver, "bAZ").as_deref(), Some("by-class"));
        assert_eq!(icon_of(&resolver, "none"), None);
    }

    #[test]
    fn nothing_is_read_before_the_first_call_and_the_index_waits_for_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        write(&apps, "a.desktop", "[Desktop Entry]\nIcon=a\n");
        let resolver = resolver(&dir);
        {
            let resolver = resolver.lock().unwrap();
            assert!(resolver.seen.is_none() && resolver.classes.is_none());
        }
        assert_eq!(icon_of(&resolver, "a").as_deref(), Some("a"));
        assert!(
            resolver.lock().unwrap().classes.is_none(),
            "a named entry needs no index"
        );
        assert_eq!(icon_of(&resolver, "zzz"), None);
        assert!(resolver.lock().unwrap().classes.is_some());
    }

    #[test]
    fn answers_are_kept_until_a_directory_changes() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        write(&apps, "a.desktop", "[Desktop Entry]\nIcon=first\n");
        let resolver = resolver(&dir);
        assert_eq!(icon_of(&resolver, "a").as_deref(), Some("first"));
        // an edit in place leaves the directory alone: the answer stands
        write(&apps, "a.desktop", "[Desktop Entry]\nIcon=second\n");
        assert_eq!(icon_of(&resolver, "a").as_deref(), Some("first"));
        assert_eq!(icon_of(&resolver, "late"), None);
        // a new entry changes the directory's modification time
        let before = fs::metadata(&apps).unwrap().modified().unwrap();
        write(&apps, "late.desktop", "[Desktop Entry]\nIcon=late-icon\n");
        // a coarse file system clock may not have moved yet
        fs::File::open(&apps)
            .unwrap()
            .set_modified(before + std::time::Duration::from_secs(1))
            .unwrap();
        assert_eq!(icon_of(&resolver, "late").as_deref(), Some("late-icon"));
        assert_eq!(icon_of(&resolver, "a").as_deref(), Some("second"));
    }

    #[test]
    fn an_entry_in_a_subdirectory_is_found_by_its_id_and_its_class() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        write(
            &apps.join("wine/Programs"),
            "notepad.desktop",
            "[Desktop Entry]\nIcon=notepad-icon\nStartupWMClass=Notepad.exe\n",
        );
        let resolver = resolver(&dir);
        assert_eq!(
            icon_of(&resolver, "wine-Programs-notepad").as_deref(),
            Some("notepad-icon")
        );
        assert_eq!(
            icon_of(&resolver, "notepad.exe").as_deref(),
            Some("notepad-icon")
        );
    }

    #[test]
    fn answers_are_dropped_when_a_directory_is_switched_to_another_path() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        write(&first, "a.desktop", "[Desktop Entry]\nIcon=first\n");
        write(&second, "a.desktop", "[Desktop Entry]\nIcon=second\n");
        // a store directory keeps one modification time whatever it holds
        let same = fs::metadata(&first).unwrap().modified().unwrap();
        fs::File::open(&second).unwrap().set_modified(same).unwrap();
        let link = dir.path().join("applications");
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let resolver = Mutex::new(Resolver::new(vec![link.clone()]));
        assert_eq!(icon_of(&resolver, "a").as_deref(), Some("first"));
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        assert_eq!(icon_of(&resolver, "a").as_deref(), Some("second"));
    }

    #[test]
    fn ids_that_are_no_file_name_are_no_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        write(&apps, "a.desktop", "[Desktop Entry]\nIcon=a\n");
        write(
            dir.path(),
            "outside.desktop",
            "[Desktop Entry]\nIcon=outside\n",
        );
        let resolver = resolver(&dir);
        assert_eq!(icon_of(&resolver, "../outside").as_deref(), None);
        let absolute = dir.path().join("outside").display().to_string();
        assert_eq!(icon_of(&resolver, &absolute).as_deref(), None);
        assert_eq!(icon_of(&resolver, &"x".repeat(300)).as_deref(), None);
        assert_eq!(icon_of(&resolver, "a\0b").as_deref(), None);
        assert!(!is_file_name(""));
    }

    #[test]
    fn the_answers_kept_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let resolver = resolver(&dir);
        for id in 0..10_000 {
            icon_of(&resolver, &format!("window-{id}"));
        }
        let kept = resolver.lock().unwrap().icons.len();
        assert!(kept > 0 && kept <= 512, "{kept} ids kept");
    }

    #[test]
    fn a_fifo_entry_is_skipped_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("applications");
        fs::create_dir_all(&apps).unwrap();
        atria_pictures::files::fifo(&apps.join("f.desktop")).unwrap();
        let resolver = resolver(&dir);
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // the receiver is gone after a timeout
            drop(sent.send(icon_of(&resolver, "f")));
        });
        let answer = received.recv_timeout(std::time::Duration::from_secs(1));
        assert_eq!(answer, Ok(None));
    }
}
