//! Where the shell on one Wayland display keeps its sockets and markers:
//! `$XDG_RUNTIME_DIR/atria/<display>/`. It owns the path, and [`make_private`] makes the
//! directory the user's own; locking it and the sockets inside belong to whoever uses it.

use std::ffi::{OsStr, OsString};
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags, fchmod, fstat, open};
use rustix::process::getuid;

/// The display libwayland connects to when `WAYLAND_DISPLAY` is unset.
const DEFAULT_DISPLAY: &str = "wayland-0";

/// The display `WAYLAND_DISPLAY` names: an unset or empty one is `wayland-0`, as for libwayland.
#[must_use]
pub fn display_name(display: Option<OsString>) -> OsString {
    display
        .filter(|display| !display.is_empty())
        .unwrap_or_else(|| DEFAULT_DISPLAY.into())
}

/// The directory of the shell on `display` (`WAYLAND_DISPLAY`) under `runtime_dir`
/// (`XDG_RUNTIME_DIR`), as [`display_name`] reads the display.
///
/// `None` when `runtime_dir` is unset or not absolute: there is no place to put it.
#[must_use]
pub fn display_dir(runtime_dir: Option<OsString>, display: Option<OsString>) -> Option<PathBuf> {
    let runtime_dir = runtime_dir
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())?;
    Some(
        runtime_dir
            .join("atria")
            .join(dir_name(&display_name(display))),
    )
}

/// [`display_dir`] for this process's `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY`.
#[must_use]
pub fn display_dir_from_env() -> Option<PathBuf> {
    display_dir(
        std::env::var_os("XDG_RUNTIME_DIR"),
        std::env::var_os("WAYLAND_DISPLAY"),
    )
}

/// Creates `dir`, a [`display_dir`], and its parent where they are missing, and makes both the
/// user's own.
///
/// Each becomes a real directory, owned by this process's user, with mode `0700`. A directory of
/// the user's that others may read is made private; that is how a directory another program made
/// there with a looser mode is fixed.
///
/// Call it before anything is put in the directory: whoever else could write to it could replace
/// the sockets and markers it holds, and a symlink in its place would send writes elsewhere.
///
/// # Errors
///
/// When a directory can't be created or opened, when one is a symlink or no directory, when one
/// belongs to another user (`PermissionDenied`), or when its mode can't be set.
pub fn make_private(dir: &Path) -> io::Result<()> {
    let Some(parent) = dir.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a runtime directory has a parent",
        ));
    };
    for path in [parent, dir] {
        match DirBuilder::new().mode(0o700).create(path) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            Ok(()) | Err(_) => {}
        }
        own(path)?;
    }
    Ok(())
}

/// Checks that `path` is a directory of the user's and makes it `0700`, through one descriptor
/// opened without following a symlink, so nothing can be swapped in between.
fn own(path: &Path) -> io::Result<()> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory = open(path, flags, Mode::empty()).map_err(|error| {
        io::Error::new(
            io::Error::from(error).kind(),
            format!("{} is no directory of its own", path.display()),
        )
    })?;
    let stat = fstat(&directory)?;
    if stat.st_uid != getuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to another user", path.display()),
        ));
    }
    if stat.st_mode & 0o077 != 0 {
        fchmod(&directory, Mode::RWXU)?;
    }
    Ok(())
}

/// `display` as one path component. `WAYLAND_DISPLAY` may be an absolute path, so every byte
/// but ASCII letters, digits, `-`, and `_` is percent-encoded: `wayland-1` stays as it is, and no
/// display turns into `..` or reaches outside the directory.
fn dir_name(display: &OsStr) -> String {
    display
        .as_encoded_bytes()
        .iter()
        .map(|&byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use super::*;

    #[test]
    fn the_display_is_one_path_component() {
        let dir = |display: Option<&str>| {
            display_dir(Some("/run/user/1000".into()), display.map(OsString::from)).unwrap()
        };
        assert_eq!(
            dir(Some("wayland-1")),
            Path::new("/run/user/1000/atria/wayland-1")
        );
        assert_eq!(dir(None), Path::new("/run/user/1000/atria/wayland-0"));
        assert_eq!(dir(Some("")), dir(None));
        assert_eq!(
            dir(Some("/tmp/wayland-1")),
            Path::new("/run/user/1000/atria/%2Ftmp%2Fwayland-1")
        );
        assert_eq!(dir(Some("..")), Path::new("/run/user/1000/atria/%2E%2E"));
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn the_directory_and_its_parent_are_made_private() {
        let runtime = tempfile::tempdir().unwrap();
        let dir = display_dir(Some(runtime.path().into()), Some("wayland-1".into())).unwrap();
        make_private(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(dir.parent().unwrap()), 0o700);

        // a directory something else made readable to others is the user's: it becomes private
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        make_private(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn a_symlink_in_place_of_either_directory_is_refused() {
        let runtime = tempfile::tempdir().unwrap();
        let elsewhere = runtime.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let dir = display_dir(Some(runtime.path().into()), Some("wayland-1".into())).unwrap();
        std::fs::create_dir(dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
        assert!(make_private(&dir).is_err());

        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&elsewhere, other.path().join("atria")).unwrap();
        let dir = display_dir(Some(other.path().into()), Some("wayland-1".into())).unwrap();
        assert!(make_private(&dir).is_err());
        assert!(
            !elsewhere.join("wayland-1").exists(),
            "nothing was made through the link"
        );
    }

    #[test]
    fn a_runtime_dir_is_needed() {
        for runtime_dir in [None, Some(""), Some("relative/dir")] {
            assert_eq!(display_dir(runtime_dir.map(OsString::from), None), None);
        }
    }

    #[test]
    fn a_file_in_place_of_the_directory_is_refused() {
        let runtime = tempfile::tempdir().unwrap();
        let dir = display_dir(Some(runtime.path().into()), Some("wayland-1".into())).unwrap();
        std::fs::create_dir(dir.parent().unwrap()).unwrap();
        std::fs::write(&dir, "").unwrap();
        assert!(make_private(&dir).is_err());
    }
}
