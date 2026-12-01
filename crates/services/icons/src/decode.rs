//! Finding and decoding icons and pictures, on the blocking pool.

use std::path::PathBuf;
use std::sync::Mutex;

use atria_core::Pixels;
use atria_pictures::{decoded, file_path};

use crate::app::{Resolver, icon_of};
use crate::inherit;

/// The longest file name Linux allows, so the longest an icon name can be.
const NAME_MAX: usize = 255;

/// What an icon is looked up by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Candidate {
    /// A name in the theme, and nothing else: never a path or a URL, which a config's binding
    /// may build from anything.
    Theme(String),
    /// A name in the theme, a path or a `file://` URL: for the senders a service has vetted
    /// (notifications).
    Name(String),
    /// An application's id, or a desktop file id (`firefox.desktop`): its desktop entry's icon,
    /// a name or a path (the user's own entries), else the id as an icon name.
    App(String),
}

/// Finds and decodes the first of `candidates` that has a file, at `size` pixels. Names are looked
/// up in `theme`, a theme's directory name. Blocks on file I/O: call it from the blocking pool.
pub(crate) fn load_first(
    candidates: &[Candidate],
    size: u32,
    theme: &str,
    applications: &Mutex<Resolver>,
) -> Option<Pixels> {
    candidates.iter().find_map(|candidate| match candidate {
        Candidate::Theme(name) => decoded(&theme_path(name, size, theme)?, size),
        Candidate::Name(name) => load(name, size, theme),
        Candidate::App(id) => {
            let id = id.strip_suffix(".desktop").unwrap_or(id);
            icon_of(applications, id)
                .and_then(|icon| load(&icon, size, theme))
                .or_else(|| {
                    // an id is a name in the theme, never a path
                    (!id.contains(['/', '\0'])).then(|| load(id, size, theme))?
                })
        }
    })
}

/// Finds and decodes `name` at `size` pixels: a path, a `file://` URL, or a name in `theme`.
fn load(name: &str, size: u32, theme: &str) -> Option<Pixels> {
    decoded(&path_of(name, size, theme)?, size)
}

fn path_of(name: &str, size: u32, theme: &str) -> Option<PathBuf> {
    file_path(name).or_else(|| theme_path(name, size, theme))
}

/// The file of the icon `name` in `theme`, `None` when `name` isn't an icon name or the theme has
/// none.
fn theme_path(name: &str, size: u32, theme: &str) -> Option<PathBuf> {
    if !is_theme_name(name) {
        return None;
    }
    let size = u16::try_from(size).unwrap_or(u16::MAX);
    // no `with_cache()`: its process-wide table keeps every name asked for, found or not, and
    // never evicts one; the Icons cache remembers the answers within its bound
    let find = |theme: &str| {
        freedesktop_icons::lookup(name)
            // the pixels wanted, as a size at scale 1: themes rarely have scaled directories,
            // which the lookup matches only exactly
            .with_size(size)
            .with_theme(theme)
            .find()
    };
    let found = find(theme);
    let ancestors = inherit::ancestors(theme);
    // the lookup follows `Inherits` one level, then falls back to hicolor and the pixmaps: a
    // result outside the theme and its ancestors is that fallback, and a theme further up may
    // have the icon
    let found = if ancestors.levels.len() < 2
        || found.as_deref().is_some_and(|path| ancestors.contain(path))
    {
        found
    } else {
        ancestors
            .levels
            .iter()
            .skip(1)
            .flatten()
            .filter_map(|name| find(name))
            .find(|path| ancestors.contain(path))
            .or(found)
    };
    // its last fallback reads a bare name as a path, relative to the working directory: the
    // shell's home, which a sandboxed sender's icon name mustn't reach
    found.filter(|path| path.is_absolute())
}

/// Whether `name` can be the file name of an icon in a theme: no `/` or NUL, and short enough
/// that the lookup doesn't format megabytes into every candidate path.
fn is_theme_name(name: &str) -> bool {
    !name.contains(['/', '\0']) && name.len() <= NAME_MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_and_paths_are_files() {
        assert_eq!(
            path_of("file:///tmp/a%20b.png", 32, "hicolor"),
            Some(PathBuf::from("/tmp/a b.png"))
        );
        assert_eq!(
            path_of("/tmp/x.svg", 32, "hicolor"),
            Some(PathBuf::from("/tmp/x.svg"))
        );
    }

    #[test]
    fn a_name_that_is_no_file_name_is_no_theme_lookup() {
        assert!(is_theme_name("folder"));
        assert!(is_theme_name(&"x".repeat(NAME_MAX)));
        assert!(!is_theme_name(&"x".repeat(NAME_MAX + 1)));
        assert!(!is_theme_name("a/b"));
        assert!(!is_theme_name("a\0b"));
        assert_eq!(path_of(&"x".repeat(1 << 20), 32, "hicolor"), None);
    }

    const CWD_PROBE: &str = "ATRIA_TEST_ICONS_CWD_PROBE";

    /// The lookup reads the environment's icon directories once per process, so the probe runs in
    /// a child of this test binary with its own `HOME`, data directories and working directory.
    #[test]
    fn a_name_found_only_in_the_working_directory_is_no_icon() {
        let dir = tempfile::tempdir().unwrap();
        image::RgbaImage::new(1, 1)
            .save(dir.path().join("atria-cwd-probe.png"))
            .unwrap();
        // without a hicolor theme the lookup gives up before its fallbacks
        let hicolor = dir.path().join("icons/hicolor");
        std::fs::create_dir_all(&hicolor).unwrap();
        std::fs::write(hicolor.join("index.theme"), "[Icon Theme]\nName=Hicolor\n").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "decode::tests::cwd_probe", "--nocapture"])
            .current_dir(dir.path())
            .env(CWD_PROBE, "1")
            .env("HOME", dir.path())
            .env("XDG_DATA_HOME", dir.path())
            .env("XDG_DATA_DIRS", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn cwd_probe() {
        if std::env::var_os(CWD_PROBE).is_some() {
            assert_eq!(path_of("atria-cwd-probe", 32, "hicolor"), None);
        }
    }

    const INHERITS_PROBE: &str = "ATRIA_TEST_ICONS_INHERITS_PROBE";

    /// `child` inherits `parent`, which inherits `grand`, which inherits `child` again; only
    /// `grand` has the icon. The lookup reads the environment's icon directories once per
    /// process, so the probe runs in a child of this test binary.
    #[test]
    fn an_icon_of_a_grandparent_theme_is_found_and_a_cycle_ends() {
        let dir = tempfile::tempdir().unwrap();
        let theme = |name: &str, inherits: &str| {
            let root = dir.path().join("icons").join(name);
            std::fs::create_dir_all(root.join("16x16/apps")).unwrap();
            std::fs::write(
                root.join("index.theme"),
                format!(
                    "[Icon Theme]\nName={name}\nInherits={inherits}\nDirectories=16x16/apps\n\n[16x16/apps]\nSize=16\nType=Fixed\n"
                ),
            )
            .unwrap();
            root
        };
        theme("hicolor", "");
        theme("child", "parent");
        theme("parent", "grand");
        let grand = theme("grand", "child");
        image::RgbaImage::new(1, 1)
            .save(grand.join("16x16/apps/atria-deep.png"))
            .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "decode::tests::inherits_probe", "--nocapture"])
            .current_dir(dir.path())
            .env(INHERITS_PROBE, grand.join("16x16/apps/atria-deep.png"))
            .env("HOME", dir.path())
            .env("XDG_DATA_HOME", dir.path())
            .env("XDG_DATA_DIRS", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn inherits_probe() {
        if let Some(expected) = std::env::var_os(INHERITS_PROBE) {
            assert_eq!(
                theme_path("atria-deep", 16, "child"),
                Some(PathBuf::from(expected))
            );
            assert_eq!(theme_path("atria-none", 16, "child"), None);
        }
    }

    #[test]
    fn an_app_id_that_is_a_path_is_no_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
            .save(&png)
            .unwrap();
        let resolver = Mutex::new(Resolver::new(Vec::new()));
        let id = png.display().to_string();
        assert!(load_first(&[Candidate::App(id.clone())], 4, "hicolor", &resolver).is_none());
        assert!(load_first(&[Candidate::Name(id.clone())], 4, "hicolor", &resolver).is_some());
        assert!(
            load_first(&[Candidate::Theme(id)], 4, "hicolor", &resolver).is_none(),
            "a theme name is never a path"
        );
        let url = format!("file://{}", png.display());
        assert!(load_first(&[Candidate::Theme(url)], 4, "hicolor", &resolver).is_none());
    }

    #[test]
    fn a_desktop_file_id_gives_its_entrys_icon_and_a_path_there_loads() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("waydroid-app.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
            .save(&png)
            .unwrap();
        let applications = dir.path().join("applications");
        std::fs::create_dir(&applications).unwrap();
        std::fs::write(
            applications.join("waydroid.app.desktop"),
            format!("[Desktop Entry]\nName=App\nIcon={}\n", png.display()),
        )
        .unwrap();
        let resolver = Mutex::new(Resolver::new(vec![applications]));
        for id in ["waydroid.app.desktop", "waydroid.app"] {
            assert!(
                load_first(&[Candidate::App(id.to_owned())], 4, "hicolor", &resolver).is_some(),
                "{id}"
            );
        }
    }
}
