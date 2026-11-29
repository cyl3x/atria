//! Reading the desktop entries of the applications directories.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use atria_core::error_chain;
use atria_pictures::files::{ENTRY_CAP, read_regular_text};
use freedesktop_desktop_entry::DesktopEntry;

use crate::Backends;
use crate::application::{Action, Application};

/// How deep below `applications/` entries are looked for; a cycle of symlinks ends here.
const DEPTH: usize = 8;

/// What a read found.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// The applications to show, in name order.
    pub(crate) applications: Vec<Application>,
    /// The directories below the applications directories, which hold entries too.
    pub(crate) directories: Vec<PathBuf>,
}

/// Reads every applications directory, the first one in `backends` winning for an id, so a user's
/// entry hides the system's, and an entry that is `Hidden` hides the ones it shadows. Blocking.
pub(crate) fn scan(backends: &Backends) -> Scan {
    let mut scan = Scan::default();
    let mut seen = HashSet::new();
    for root in &backends.applications {
        read_directory(backends, root, root, 0, &mut seen, &mut scan);
    }
    scan.applications.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    scan
}

fn read_directory(
    backends: &Backends,
    root: &Path,
    directory: &Path,
    depth: usize,
    seen: &mut HashSet<String>,
    scan: &mut Scan,
) {
    let listing = match fs::read_dir(directory) {
        Ok(listing) => listing,
        Err(error) => {
            // a missing directory is just empty
            tracing::debug!(directory = %directory.display(), %error, "applications directory isn't read");
            return;
        }
    };
    let mut paths: Vec<PathBuf> = listing.filter_map(|item| Some(item.ok()?.path())).collect();
    paths.sort();
    for path in paths {
        // metadata follows symlinks, which a profile's entries are
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            if depth < DEPTH {
                scan.directories.push(path.clone());
                read_directory(backends, root, &path, depth + 1, seen, scan);
            }
        } else if path.extension() == Some(OsStr::new("desktop"))
            && let Some(id) = desktop_file_id(root, &path)
            && seen.insert(id.clone())
            && let Some(application) = read_entry(backends, &id, &path)
        {
            scan.applications.push(application);
        }
    }
}

/// The application with desktop file id `id`, read from the one file that has it, or `None` when
/// no directory has it or the first that does says it isn't one to show (as [`scan`] does).
/// Blocking.
pub(crate) fn read_one(backends: &Backends, id: &str) -> Option<Application> {
    backends
        .applications
        .iter()
        .find_map(|root| locate(root, id))
        .and_then(|path| read_entry(backends, id, &path))
}

/// The application windows of the app id `app_id` belong to by the name of its entry (also in
/// lower case); `None` for an id that is empty or has no entry. Blocking.
pub(crate) fn find_named(backends: &Backends, app_id: &str) -> Option<Application> {
    if app_id.is_empty() {
        return None;
    }
    let lower = app_id.to_lowercase();
    [app_id, lower.as_str()]
        .into_iter()
        .find_map(|name| read_one(backends, &format!("{name}.desktop")))
}

/// The applications by their `StartupWMClass` in ASCII lower case, the first in name order for a
/// class: what an app id without an entry of its name is looked up in. Blocking; it reads every
/// entry.
pub(crate) fn class_index(backends: &Backends) -> HashMap<String, Application> {
    let mut index = HashMap::new();
    for application in scan(backends).applications {
        if !application.wm_class.is_empty() {
            index
                .entry(application.wm_class.to_ascii_lowercase())
                .or_insert(application);
        }
    }
    index
}

/// Where the applications directories stood when something was read from them: each one's
/// resolved path and modification time. A NixOS profile switch points a directory at another
/// store path whose modification time is the same, so the path is part of it.
pub(crate) type Signature = Vec<(Option<PathBuf>, Option<SystemTime>)>;

/// The signature of the applications directories now. Blocking.
pub(crate) fn signature(backends: &Backends) -> Signature {
    backends
        .applications
        .iter()
        .map(|root| {
            (
                fs::canonicalize(root).ok(),
                fs::metadata(root)
                    .and_then(|metadata| metadata.modified())
                    .ok(),
            )
        })
        .collect()
}

/// The applications by `StartupWMClass` as they were at `signature`.
#[derive(Debug)]
pub(crate) struct Classes {
    signature: Signature,
    map: HashMap<String, Application>,
}

/// What looking up one app id found, and what the next lookup can reuse.
#[derive(Debug)]
pub(crate) struct Resolved {
    pub(crate) application: Option<Application>,
    /// The class index the lookup used or built; `None` when it needed none and the one it was
    /// given is out of date.
    pub(crate) classes: Option<Arc<Classes>>,
    /// The directories as the lookup found them.
    pub(crate) signature: Signature,
}

/// The application whose windows carry `app_id`: the entry named after it, else the one with
/// that `StartupWMClass`. A class index from before the directories changed (its signature
/// differs) is rebuilt, not trusted. Blocking.
pub(crate) fn resolve(
    backends: &Backends,
    app_id: &str,
    previous: Option<Arc<Classes>>,
) -> Resolved {
    let signature = signature(backends);
    let mut classes = previous.filter(|classes| classes.signature == signature);
    let mut application = find_named(backends, app_id);
    if application.is_none() && !app_id.is_empty() {
        let index = classes.get_or_insert_with(|| {
            Arc::new(Classes {
                signature: signature.clone(),
                map: class_index(backends),
            })
        });
        application = index.map.get(&app_id.to_ascii_lowercase()).cloned();
    }
    Resolved {
        application,
        classes,
        signature,
    }
}

/// Where the file of desktop file id `id` is below `root`: the id as a file name, or with some of
/// its `-` read as `/`, since that is how [`scan`] makes the id of a file in a subdirectory.
fn locate(root: &Path, id: &str) -> Option<PathBuf> {
    // an id is no path: nothing climbs out of the directory
    if id.contains('/') {
        return None;
    }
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

/// The path of `path` below `root`, with `/` turned into `-`.
fn desktop_file_id(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<&str> = relative.iter().map(OsStr::to_str).collect::<Option<_>>()?;
    Some(parts.join("-"))
}

/// `text` with every backslash that doesn't start one of the specification's escapes (`\s`, `\n`,
/// `\t`, `\r`, `\\`) doubled, so it reads as itself. The parser fails the whole file on such a
/// backslash (`Keywords=C\;C++;`, `Comment[xx]=a\qb`).
fn keep_unknown_escapes(text: &str) -> Cow<'_, str> {
    if !text.contains('\\') {
        return Cow::Borrowed(text);
    }
    let mut kept = String::with_capacity(text.len() + 8);
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        kept.push(character);
        if character != '\\' {
            continue;
        }
        if matches!(characters.peek(), Some('s' | 'n' | 't' | 'r' | '\\')) {
            kept.extend(characters.next());
        } else {
            kept.push('\\');
        }
    }
    Cow::Owned(kept)
}

/// The application an entry describes, or `None` when it isn't one to show: another `Type`, no
/// name or `Exec`, `NoDisplay`, `Hidden`, not for this desktop, or a `TryExec` that isn't there.
fn read_entry(backends: &Backends, id: &str, path: &Path) -> Option<Application> {
    let Some(text) = read_regular_text(path, ENTRY_CAP) else {
        tracing::debug!(path = %path.display(), "desktop entry isn't a regular text file within its size cap");
        return None;
    };
    let entry = match DesktopEntry::from_str(
        path,
        &keep_unknown_escapes(&text),
        Some(backends.locales.as_slice()),
    ) {
        Ok(entry) => entry,
        Err(error) => {
            tracing::debug!(path = %path.display(), error = %error_chain(&error), "desktop entry isn't read");
            return None;
        }
    };
    if entry.type_() != Some("Application")
        || entry.no_display()
        || entry.hidden()
        || !shown_in(&entry, &backends.desktops)
        || !entry
            .try_exec()
            .is_none_or(|program| found(program, &backends.path))
    {
        return None;
    }
    let locales = &backends.locales;
    let name = entry.name(locales).filter(|name| !name.is_empty())?;
    let command = entry.exec()?;
    let actions = entry
        .actions()
        .unwrap_or_default()
        .into_iter()
        .filter(|action| !action.is_empty())
        .filter_map(|action| {
            Some(Action {
                id: action.to_owned(),
                name: entry.action_name(action, locales)?.into_owned(),
                exec: entry.action_exec(action)?.to_owned(),
            })
        })
        .collect();
    let keywords: Vec<String> = entry
        .keywords(locales)
        .unwrap_or_default()
        .into_iter()
        .filter(|keyword| !keyword.is_empty())
        .map(Cow::into_owned)
        .collect();
    let categories = entry
        .categories()
        .unwrap_or_default()
        .into_iter()
        .filter(|category| !category.is_empty())
        .map(str::to_owned)
        .collect();
    Some(
        Application {
            id: id.to_owned(),
            name: name.into_owned(),
            generic_name: entry
                .generic_name(locales)
                .map(Cow::into_owned)
                .unwrap_or_default(),
            comment: entry
                .comment(locales)
                .map(Cow::into_owned)
                .unwrap_or_default(),
            icon: entry.icon().unwrap_or_default().to_owned(),
            wm_class: entry.startup_wm_class().unwrap_or_default().to_owned(),
            terminal: entry.terminal(),
            categories,
            actions,
            exec: command.to_owned(),
            directory: PathBuf::from(entry.path().unwrap_or_default()),
            path: path.to_owned(),
            ..Application::default()
        }
        .indexed(&keywords),
    )
}

/// `OnlyShowIn` and `NotShowIn` against the current desktops, compared without regard to case.
fn shown_in(entry: &DesktopEntry, desktops: &[String]) -> bool {
    let listed = |names: Vec<&str>| {
        names.iter().any(|name| {
            desktops
                .iter()
                .any(|desktop| desktop.eq_ignore_ascii_case(name))
        })
    };
    let only = entry.only_show_in().unwrap_or_default();
    let not = entry.not_show_in().unwrap_or_default();
    (only.is_empty() || listed(only)) && !listed(not)
}

/// Whether `program` is an executable file: an absolute path as it is, a name in a `path`
/// directory.
fn found(program: &str, path: &[PathBuf]) -> bool {
    let executable = |candidate: &Path| {
        fs::metadata(candidate)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    if Path::new(program).is_absolute() {
        executable(Path::new(program))
    } else {
        path.iter()
            .any(|directory| executable(&directory.join(program)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of fixtures standing for `/usr/share/applications`.
    fn directory(entries: &[(&str, &str)]) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        for (name, content) in entries {
            let path = directory.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        directory
    }

    fn entry(extra: &str) -> String {
        format!("[Desktop Entry]\nType=Application\nName=App\nExec=app\n{extra}")
    }

    fn entry_with_exec(exec: &str) -> String {
        format!("[Desktop Entry]\nType=Application\nName=App\nExec={exec}\n")
    }

    fn backends(directories: &[&Path]) -> Backends {
        Backends {
            applications: directories.iter().map(|path| path.to_path_buf()).collect(),
            locales: vec!["de_DE".to_owned()],
            desktops: vec!["sway".to_owned()],
            path: vec![],
            ..Backends::default()
        }
    }

    fn ids(scan: &Scan) -> Vec<&str> {
        scan.applications
            .iter()
            .map(|app| app.id.as_str())
            .collect()
    }

    #[test]
    fn an_entry_is_read_with_everything_the_view_shows() {
        let files = directory(&[(
            "editor.desktop",
            "[Desktop Entry]\nType=Application\nName=Editor\nName[de]=Texteditor\n\
             GenericName=Text Editor\nGenericName[de]=Texteditor-Typ\nComment=Edits text\n\
             Keywords=notes;writing;\nKeywords[de]=Notizen;\nCategories=Utility;;TextEditor;\nIcon=editor\nTerminal=true\n\
             Path=/work\nExec=editor %F\nActions=new;broken;\n\n\
             [Desktop Action new]\nName=New\nName[de]=Neu\nExec=editor --new\n\n\
             [Desktop Action broken]\nName=No exec\n",
        )]);
        let scan = scan(&backends(&[files.path()]));
        let [application] = scan.applications.as_slice() else {
            panic!("{scan:?}");
        };
        assert_eq!(application.id, "editor.desktop");
        assert_eq!(application.name, "Texteditor");
        assert_eq!(application.generic_name, "Texteditor-Typ");
        assert_eq!(application.comment, "Edits text");
        assert_eq!(application.icon, "editor");
        assert_eq!(application.categories, ["Utility", "TextEditor"]);
        assert!(application.terminal);
        assert_eq!(application.exec, "editor %F");
        assert_eq!(application.directory, PathBuf::from("/work"));
        assert_eq!(application.path, files.path().join("editor.desktop"));
        assert_eq!(
            application.actions,
            [Action {
                id: "new".to_owned(),
                name: "Neu".to_owned(),
                exec: "editor --new".to_owned(),
            }]
        );
    }

    #[test]
    fn names_fall_back_from_the_region_to_the_language_and_the_default() {
        let files = directory(&[("a.desktop", &entry("Name[de]=Deutsch\nName[fr]=Francais\n"))]);
        let name = |locales: &[&str]| {
            let mut backends = backends(&[files.path()]);
            backends.locales = locales.iter().map(|locale| (*locale).to_owned()).collect();
            scan(&backends).applications[0].name.clone()
        };
        assert_eq!(name(&["de_AT"]), "Deutsch");
        assert_eq!(name(&["fr"]), "Francais");
        assert_eq!(name(&["nb"]), "App");
        assert_eq!(name(&[]), "App");
    }

    #[test]
    fn entries_that_are_not_shown_are_left_out() {
        let executable = directory(&[("tool", "#!/bin/sh\n")]);
        let tool = executable.path().join("tool");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let plain = directory(&[("plain", "")]);
        let files = directory(&[
            ("shown.desktop", &entry("")),
            (
                "link.desktop",
                "[Desktop Entry]\nType=Link\nName=L\nURL=x\n",
            ),
            ("nodisplay.desktop", &entry("NoDisplay=true\n")),
            ("hidden.desktop", &entry("Hidden=true\n")),
            (
                "noname.desktop",
                "[Desktop Entry]\nType=Application\nExec=x\n",
            ),
            (
                "noexec.desktop",
                "[Desktop Entry]\nType=Application\nName=N\n",
            ),
            ("only-kde.desktop", &entry("OnlyShowIn=KDE;GNOME;\n")),
            ("only-sway.desktop", &entry("OnlyShowIn=KDE;Sway;\n")),
            ("not-sway.desktop", &entry("NotShowIn=Sway;\n")),
            ("not-kde.desktop", &entry("NotShowIn=KDE;\n")),
            (
                "tryexec-missing.desktop",
                &entry("TryExec=missing-program\n"),
            ),
            ("tryexec-path.desktop", &entry("TryExec=tool\n")),
            (
                "tryexec-absolute.desktop",
                &entry(&format!("TryExec={}\n", tool.display())),
            ),
            (
                "tryexec-plain.desktop",
                &entry(&format!(
                    "TryExec={}\n",
                    plain.path().join("plain").display()
                )),
            ),
            ("broken.desktop", "this is not an entry"),
            ("readme.txt", "not an entry"),
        ]);
        let mut backends = backends(&[files.path()]);
        backends.path = vec![executable.path().to_path_buf()];
        let scan = scan(&backends);
        let mut found = ids(&scan);
        found.sort_unstable();
        assert_eq!(
            found,
            [
                "not-kde.desktop",
                "only-sway.desktop",
                "shown.desktop",
                "tryexec-absolute.desktop",
                "tryexec-path.desktop"
            ]
        );
    }

    #[test]
    fn the_first_directory_wins_for_an_id_and_a_hidden_entry_shadows() {
        let user = directory(&[
            (
                "a.desktop",
                "[Desktop Entry]\nType=Application\nName=User A\nExec=a\n",
            ),
            ("gone.desktop", &entry("Hidden=true\n")),
        ]);
        let system = directory(&[
            (
                "a.desktop",
                "[Desktop Entry]\nType=Application\nName=System A\nExec=a\n",
            ),
            ("gone.desktop", &entry("")),
            (
                "b.desktop",
                "[Desktop Entry]\nType=Application\nName=System B\nExec=b\n",
            ),
        ]);
        let scan = scan(&backends(&[user.path(), system.path()]));
        let names: Vec<_> = scan
            .applications
            .iter()
            .map(|app| (&*app.id, &*app.name))
            .collect();
        assert_eq!(names, [("b.desktop", "System B"), ("a.desktop", "User A")]);
    }

    #[test]
    fn a_subdirectory_makes_the_id_and_is_reported() {
        let files = directory(&[("kde/dolphin.desktop", &entry("Name=Dolphin\n"))]);
        let scan = scan(&backends(&[files.path()]));
        assert_eq!(ids(&scan), ["kde-dolphin.desktop"]);
        assert_eq!(scan.directories, [files.path().join("kde")]);
    }

    #[test]
    fn applications_are_ordered_by_name_without_regard_to_case() {
        let files = directory(&[
            (
                "z.desktop",
                "[Desktop Entry]\nType=Application\nName=alpha\nExec=z\n",
            ),
            (
                "y.desktop",
                "[Desktop Entry]\nType=Application\nName=Beta\nExec=y\n",
            ),
            (
                "x.desktop",
                "[Desktop Entry]\nType=Application\nName=Alpha\nExec=x\n",
            ),
        ]);
        let scan = scan(&backends(&[files.path()]));
        assert_eq!(ids(&scan), ["x.desktop", "z.desktop", "y.desktop"]);
    }

    #[test]
    fn one_entry_is_read_by_its_id_alone() {
        let user = directory(&[("gone.desktop", &entry("Hidden=true\n"))]);
        let system = directory(&[
            ("gone.desktop", &entry("")),
            ("a.desktop", &entry("Name=A\n")),
            ("kde/dolphin.desktop", &entry("Name=Dolphin\n")),
            ("kde/sub-dir/x.desktop", &entry("Name=X\n")),
        ]);
        let backends = backends(&[user.path(), system.path()]);
        let id = |wanted: &str| read_one(&backends, wanted).map(|app| app.id);
        assert_eq!(id("a.desktop").as_deref(), Some("a.desktop"));
        assert_eq!(
            id("kde-dolphin.desktop").as_deref(),
            Some("kde-dolphin.desktop")
        );
        assert_eq!(
            id("kde-sub-dir-x.desktop").as_deref(),
            Some("kde-sub-dir-x.desktop"),
            "dashes in the path and in a directory name"
        );
        assert_eq!(id("gone.desktop"), None, "hidden shadows the system's");
        assert_eq!(id("missing.desktop"), None);
        assert_eq!(id("../a.desktop"), None, "an id is no path");
        assert_eq!(id("kde/dolphin.desktop"), None);
        assert_eq!(id("-a.desktop"), None);
    }

    #[test]
    fn an_app_id_finds_its_entry_by_name_then_by_startup_class() {
        let files = directory(&[
            ("firefox.desktop", &entry("Name=Firefox\n")),
            ("mixed.desktop", &entry("Name=Mixed\n")),
            (
                "code.desktop",
                &entry("Name=Code\nStartupWMClass=Code-OSS\n"),
            ),
            (
                "early.desktop",
                &entry("Name=Early\nStartupWMClass=shared\n"),
            ),
            ("late.desktop", &entry("Name=Late\nStartupWMClass=SHARED\n")),
        ]);
        let backends = backends(&[files.path()]);
        let classes = class_index(&backends);
        let name = |app_id: &str| {
            find_named(&backends, app_id)
                .or_else(|| classes.get(&app_id.to_ascii_lowercase()).cloned())
                .map(|app| app.name)
        };
        assert_eq!(name("firefox").as_deref(), Some("Firefox"));
        assert_eq!(
            name("Mixed").as_deref(),
            Some("Mixed"),
            "the file in lower case"
        );
        assert_eq!(
            name("code-oss").as_deref(),
            Some("Code"),
            "the class, in any case"
        );
        assert_eq!(name("Code-OSS").as_deref(), Some("Code"));
        assert_eq!(name("shared").as_deref(), Some("Early"), "the first wins");
        assert_eq!(name("nothing"), None);
        assert_eq!(name(""), None);
    }

    #[test]
    fn an_id_cannot_climb_out_of_its_directory() {
        let outer = tempfile::tempdir().unwrap();
        let root = outer.path().join("applications");
        fs::create_dir(&root).unwrap();
        fs::write(outer.path().join("outside.desktop"), entry("")).unwrap();
        fs::write(outer.path().join("x.desktop"), entry("")).unwrap();
        let backends = backends(&[&root]);
        for id in ["..-outside.desktop", ".-x.desktop", "..-..-outside.desktop"] {
            assert!(read_one(&backends, id).is_none(), "{id}");
        }
        assert!(find_named(&backends, "..-outside").is_none());
    }

    #[test]
    fn a_symlinked_directory_inside_the_root_is_followed() {
        let elsewhere = directory(&[("tool.desktop", &entry(""))]);
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join("linked")).unwrap();
        let backends = backends(&[root.path()]);
        assert!(read_one(&backends, "linked-tool.desktop").is_some());
        assert_eq!(ids(&scan(&backends)), ["linked-tool.desktop"]);
    }

    #[test]
    fn a_fifo_in_place_of_an_entry_is_refused_without_waiting() {
        let files = directory(&[("a.desktop", &entry(""))]);
        atria_pictures::files::fifo(&files.path().join("pipe.desktop")).unwrap();
        let backends = backends(&[files.path()]);
        assert_eq!(ids(&scan(&backends)), ["a.desktop"]);
        assert!(read_one(&backends, "pipe.desktop").is_none());
        assert!(
            read_entry(
                &backends,
                "pipe.desktop",
                &files.path().join("pipe.desktop")
            )
            .is_none()
        );
    }

    #[test]
    fn an_entry_over_the_size_cap_is_refused() {
        let big = entry(&format!("Comment={}\n", "x".repeat(300 << 10)));
        let files = directory(&[("big.desktop", &big)]);
        assert_eq!(ids(&scan(&backends(&[files.path()]))), [] as [&str; 0]);
    }

    #[test]
    fn a_directory_switched_to_another_path_has_another_signature() {
        let first = directory(&[]);
        let second = directory(&[]);
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("applications");
        std::os::unix::fs::symlink(first.path(), &link).unwrap();
        let before = signature(&backends(&[&link]));
        // a store directory keeps one modification time whatever it holds
        let same = fs::metadata(first.path()).unwrap().modified().unwrap();
        fs::File::open(second.path())
            .unwrap()
            .set_modified(same)
            .unwrap();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(second.path(), &link).unwrap();
        assert_eq!(
            before.first().map(|(_, modified)| modified),
            signature(&backends(&[&link]))
                .first()
                .map(|(_, modified)| modified)
        );
        assert_ne!(before, signature(&backends(&[&link])));
    }

    #[test]
    fn a_class_index_from_other_directories_is_not_trusted() {
        let old = directory(&[("a.desktop", &entry("StartupWMClass=Same\n"))]);
        let new = directory(&[("b.desktop", &entry("Name=B\nStartupWMClass=Same\n"))]);
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("applications");
        std::os::unix::fs::symlink(old.path(), &link).unwrap();
        let backends = backends(&[&link]);
        let first = resolve(&backends, "same", None);
        assert_eq!(
            first.application.map(|app| app.id).as_deref(),
            Some("a.desktop")
        );
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(new.path(), &link).unwrap();
        let second = resolve(&backends, "same", first.classes);
        assert_eq!(
            second.application.map(|app| app.id).as_deref(),
            Some("b.desktop")
        );
    }

    #[test]
    fn exec_values_are_unescaped_once() {
        let fields = crate::exec::Fields {
            name: "",
            icon: "",
            path: Path::new(""),
        };
        let files = directory(&[
            ("grep.desktop", &entry_with_exec(r#"grep -P "\\s+" f"#)),
            ("wine.desktop", &entry_with_exec(r"wine C:\\\\x")),
        ]);
        let backends = backends(&[files.path()]);
        let arguments = |id| {
            let app = read_one(&backends, id).unwrap();
            crate::exec::expand(&app.exec, &fields)
        };
        assert_eq!(arguments("grep.desktop"), ["grep", "-P", r"\s+", "f"]);
        assert_eq!(arguments("wine.desktop"), ["wine", r"C:\x"]);
    }

    #[test]
    fn a_bad_escape_does_not_hide_an_entry() {
        let files = directory(&[(
            "a.desktop",
            &entry("Keywords=C\\;C++;\nComment[xx]=a\\qb\nComment=tail\\\n"),
        )]);
        assert_eq!(ids(&scan(&backends(&[files.path()]))), ["a.desktop"]);
    }

    #[test]
    fn only_unknown_escapes_are_doubled() {
        assert_eq!(keep_unknown_escapes(r"a\sb\\c\nd"), r"a\sb\\c\nd");
        assert_eq!(keep_unknown_escapes(r"C\;C++;\q\"), r"C\\;C++;\\q\\");
        assert_eq!(keep_unknown_escapes(r"\\\x"), r"\\\\x");
    }

    #[test]
    fn a_missing_directory_is_empty() {
        let files = directory(&[("a.desktop", &entry(""))]);
        let missing = files.path().join("missing");
        let scan = scan(&backends(&[&missing, files.path()]));
        assert_eq!(ids(&scan), ["a.desktop"]);
    }

    #[test]
    fn directories_are_read_down_to_the_depth_limit_and_no_deeper() {
        let files = directory(&[
            (&format!("{}a.desktop", "d/".repeat(DEPTH)), &entry("")),
            (&format!("{}b.desktop", "e/".repeat(DEPTH + 1)), &entry("")),
        ]);
        let scan = scan(&backends(&[files.path()]));
        assert_eq!(ids(&scan), [format!("{}a.desktop", "d-".repeat(DEPTH))]);
        // the ninth directory of the deeper tree is not entered
        assert_eq!(scan.directories.len(), 2 * DEPTH);
    }

    #[test]
    fn empty_keywords_are_not_indexed() {
        let files = directory(&[("a.desktop", &entry("Keywords=editor;;text;\n"))]);
        let scan = scan(&backends(&[files.path()]));
        let keywords: Vec<String> = scan.applications[0]
            .index
            .keywords
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(keywords, ["editor", "text"]);
    }
}
