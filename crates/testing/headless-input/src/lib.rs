//! Keyboard and pointer input for the headless test session, from one virtual keyboard and one
//! virtual pointer that stay for the lifetime of a [`Devices`].
//!
//! It only ever connects to a display inside the headless session (docs/testing.md): without
//! `ATRIA_TEST_HEADLESS`, or with a display socket outside the session's directory,
//! [`Devices::connect`] refuses, so a test can never type into the user's desktop. The
//! `headless-input` binary is this library with a command line.

mod devices;
mod error;
mod keyboard;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

pub use devices::{Button, Devices};
pub use error::Error;

use keyboard::Keyboard;

/// Set by the headless session for every process it starts, to the session's directory.
const SESSION_MARKER: &str = "ATRIA_TEST_HEADLESS";

/// A check that a keysym name names a key of the us layout, for a caller that wants to reject a
/// typo before it connects. The keymap compiles once, here.
///
/// # Errors
///
/// When the us keymap does not compile. The returned function fails with [`Error::UnknownKeysym`]
/// or [`Error::NoKey`].
pub fn key_checker() -> Result<impl Fn(&str) -> Result<(), Error>, Error> {
    let keyboard = Keyboard::us()?;
    Ok(move |name: &str| keyboard.keycode(name).map(|_| ()))
}

/// The headless session's directory, if this process runs inside one: the session's marker is set
/// and the display socket in the runtime directory lies inside it or inside what its `runtime`
/// link leads to, symlinks followed. Every
/// harness that could otherwise touch the user's desktop makes this check first.
///
/// # Errors
///
/// [`Error::NotInSession`] without the marker, [`Error::MissingVariable`] without the runtime
/// directory or the display, [`Error::Resolve`] when either path doesn't resolve, and
/// [`Error::OutsideSession`] when the display is another's.
pub fn session_dir() -> Result<PathBuf, Error> {
    session_paths_of_this_process().map(|(session, _socket)| session)
}

/// The display socket of this process, if it runs in a headless session.
pub(crate) fn session_socket() -> Result<PathBuf, Error> {
    session_paths_of_this_process().map(|(_session, socket)| socket)
}

fn session_paths_of_this_process() -> Result<(PathBuf, PathBuf), Error> {
    session_paths(
        env::var_os(SESSION_MARKER),
        env::var_os("XDG_RUNTIME_DIR"),
        env::var_os("WAYLAND_DISPLAY"),
    )
}

/// The session directory as `marker` names it and the display socket, if the socket lies inside
/// the directory or the directory its `runtime` link leads to.
fn session_paths(
    marker: Option<OsString>,
    runtime_dir: Option<OsString>,
    display: Option<OsString>,
) -> Result<(PathBuf, PathBuf), Error> {
    let session = marker
        .filter(|marker| !marker.is_empty())
        .ok_or(Error::NotInSession)?;
    let runtime_dir = runtime_dir.ok_or(Error::MissingVariable {
        name: "XDG_RUNTIME_DIR",
    })?;
    let display = display.ok_or(Error::MissingVariable {
        name: "WAYLAND_DISPLAY",
    })?;
    // an absolute WAYLAND_DISPLAY replaces the runtime dir here, as it does in libwayland
    let socket = canonical(&Path::new(&runtime_dir).join(display))?;
    let resolved = canonical(Path::new(&session))?;
    // a Hyprland session's runtime dir is a link to a short directory elsewhere (its socket paths
    // need it); the link is the session's own, so what it leads to belongs to the session
    let runtime = fs::canonicalize(Path::new(&session).join("runtime")).ok();
    if socket.starts_with(&resolved) || runtime.is_some_and(|runtime| socket.starts_with(runtime)) {
        Ok((PathBuf::from(session), socket))
    } else {
        Err(Error::OutsideSession {
            socket,
            session: resolved,
        })
    }
}

fn canonical(path: &Path) -> Result<PathBuf, Error> {
    fs::canonicalize(path).map_err(|source| Error::Resolve {
        path: path.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    /// A session directory with a stand-in display socket in its runtime dir, and another
    /// session's beside it.
    struct Fixture {
        _root: tempfile::TempDir,
        session: PathBuf,
        other: PathBuf,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("session");
        let other = root.path().join("desktop");
        for dir in [&session, &other] {
            fs::create_dir_all(dir.join("runtime")).unwrap();
        }
        fs::write(session.join("runtime/wayland-1"), "").unwrap();
        fs::write(other.join("runtime/wayland-0"), "").unwrap();
        Fixture {
            _root: root,
            session,
            other,
        }
    }

    fn check(
        marker: Option<&Path>,
        runtime: Option<&Path>,
        display: Option<&str>,
    ) -> Result<(PathBuf, PathBuf), Error> {
        session_paths(
            marker.map(|path| path.as_os_str().to_owned()),
            runtime.map(|path| path.as_os_str().to_owned()),
            display.map(OsString::from),
        )
    }

    #[test]
    fn refuses_without_the_marker() {
        let f = fixture();
        let runtime = f.session.join("runtime");
        assert!(matches!(
            check(None, Some(&runtime), Some("wayland-1")),
            Err(Error::NotInSession)
        ));
        assert!(matches!(
            check(Some(Path::new("")), Some(&runtime), Some("wayland-1")),
            Err(Error::NotInSession)
        ));
    }

    #[test]
    fn refuses_a_missing_runtime_directory_or_display() {
        let f = fixture();
        let runtime = f.session.join("runtime");
        assert!(matches!(
            check(Some(&f.session), None, Some("wayland-1")),
            Err(Error::MissingVariable { .. })
        ));
        assert!(matches!(
            check(Some(&f.session), Some(&runtime), None),
            Err(Error::MissingVariable { .. })
        ));
    }

    #[test]
    fn accepts_the_session_display() {
        let f = fixture();
        let (session, socket) = check(
            Some(&f.session),
            Some(&f.session.join("runtime")),
            Some("wayland-1"),
        )
        .unwrap();
        assert_eq!(session, f.session);
        assert_eq!(
            socket,
            fs::canonicalize(f.session.join("runtime/wayland-1")).unwrap()
        );
    }

    #[test]
    fn accepts_a_display_in_the_directory_the_sessions_runtime_link_leads_to() {
        let f = fixture();
        let short = f.other.join("short");
        fs::create_dir_all(&short).unwrap();
        fs::write(short.join("wayland-1"), "").unwrap();
        fs::remove_dir_all(f.session.join("runtime")).unwrap();
        symlink(&short, f.session.join("runtime")).unwrap();
        let (_, socket) = check(Some(&f.session), Some(&short), Some("wayland-1")).unwrap();
        assert_eq!(socket, fs::canonicalize(short.join("wayland-1")).unwrap());
        // the rest of that directory's neighbourhood is not the session's
        let result = check(
            Some(&f.session),
            Some(&f.other.join("runtime")),
            Some("wayland-0"),
        );
        assert!(
            matches!(result, Err(Error::OutsideSession { .. })),
            "{result:?}"
        );
    }

    #[test]
    fn refuses_a_display_outside_the_session() {
        let f = fixture();
        let own_runtime = f.session.join("runtime");
        let other_socket = f.other.join("runtime/wayland-0");
        // a link in the session that leads out of it
        symlink(&other_socket, own_runtime.join("wayland-link")).unwrap();
        let outside = [
            (f.other.join("runtime"), "wayland-0".to_owned()),
            (own_runtime.clone(), other_socket.display().to_string()),
            (
                own_runtime.clone(),
                "../../desktop/runtime/wayland-0".to_owned(),
            ),
            (own_runtime.clone(), "wayland-link".to_owned()),
            (own_runtime, "wayland-9".to_owned()),
        ];
        for (runtime, display) in outside {
            let result = check(Some(&f.session), Some(&runtime), Some(&display));
            assert!(
                matches!(
                    result,
                    Err(Error::OutsideSession { .. } | Error::Resolve { .. })
                ),
                "{display}: {result:?}"
            );
        }
    }
}
