//! The file that remembers a lock across a restart of the shell.
//!
//! If the shell dies while the session is locked, the compositor keeps it locked and shows nothing
//! to unlock it with. The marker, which exists from the moment a lock begins until the compositor
//! has unlocked, makes the next run lock again, so the user can unlock the session with their
//! password. It lives in the shell's runtime directory, which is made private first and which
//! logout clears.
//!
//! A thread of its own does the file work, one request after the other, so the lock never waits
//! on the shared blocking pool and a write that is slow can't be overtaken by a later one. The
//! service waits for it only [`PATIENCE`]: a lock without its marker beats no lock.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use atria_core::runtime_dir::make_private;
use rustix::fs::{Mode, OFlags, open};
use tokio::sync::oneshot;
use tokio::time::timeout;
use tracing::warn;

/// How long the service waits for the file.
const PATIENCE: Duration = Duration::from_millis(500);

enum Request {
    Exists(oneshot::Sender<bool>),
    Set(bool, oneshot::Sender<bool>),
}

/// The marker's thread. It ends when this is dropped, once it is done with what it was sent.
#[derive(Debug)]
pub(crate) struct Marker {
    requests: mpsc::Sender<Request>,
}

impl Marker {
    /// Starts the thread for the file at `path`.
    pub(crate) fn spawn(path: PathBuf) -> io::Result<Self> {
        let (requests, received) = mpsc::channel();
        std::thread::Builder::new()
            .name("lock-marker".to_owned())
            .spawn(move || {
                while let Ok(request) = received.recv() {
                    match request {
                        Request::Exists(answer) => {
                            // the asker may have stopped waiting
                            let _gone = answer.send(path.try_exists().unwrap_or(false));
                        }
                        Request::Set(locked, answer) => {
                            let result = if locked { write(&path) } else { remove(&path) };
                            if let Err(error) = &result {
                                warn!(
                                    error = atria_core::error_chain(error),
                                    file = %path.display(),
                                    "keeping the lock marker: a restarted shell may not lock again"
                                );
                            }
                            let _gone = answer.send(result.is_ok());
                        }
                    }
                }
            })?;
        Ok(Self { requests })
    }

    /// Whether the marker exists; `false` when the thread doesn't say in time.
    pub(crate) async fn exists(&self) -> bool {
        let (answer, answered) = oneshot::channel();
        self.ask(Request::Exists(answer), answered).await
    }

    /// Creates the marker, or removes it; whether the file is as wanted, `false` when that isn't
    /// known in time or the file couldn't be written. The request stays queued either way.
    pub(crate) async fn set(&self, locked: bool) -> bool {
        let (answer, answered) = oneshot::channel();
        self.ask(Request::Set(locked, answer), answered).await
    }

    async fn ask(&self, request: Request, answered: oneshot::Receiver<bool>) -> bool {
        if self.requests.send(request).is_err() {
            return false;
        }
        timeout(PATIENCE, answered)
            .await
            .is_ok_and(|answer| answer.unwrap_or(false))
    }
}

fn remove(marker: &Path) -> io::Result<()> {
    match std::fs::remove_file(marker) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Creates the file with mode 0600 in a private directory, without following a link at its name.
fn write(marker: &Path) -> io::Result<()> {
    if let Some(dir) = marker.parent() {
        make_private(dir)?;
    }
    let flags =
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let descriptor = open(marker, flags, Mode::RUSR | Mode::WUSR)?;
    File::from(descriptor).write_all(b"locked\n")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn marker_in(root: &Path) -> PathBuf {
        root.join("atria").join("wayland-1").join("locked")
    }

    #[tokio::test]
    async fn the_directory_is_private_before_the_file_is_written_and_the_file_follows() {
        let root = tempfile::tempdir().unwrap();
        let path = marker_in(root.path());
        let marker = Marker::spawn(path.clone()).unwrap();
        assert!(!marker.exists().await);
        assert!(marker.set(true).await);
        assert!(marker.exists().await);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(path.parent().unwrap().parent().unwrap()), 0o700);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"locked\n");
    }

    #[tokio::test]
    async fn a_directory_that_others_may_read_is_made_private_for_the_marker() {
        let root = tempfile::tempdir().unwrap();
        let path = marker_in(root.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::set_permissions(
            path.parent().unwrap(),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let marker = Marker::spawn(path.clone()).unwrap();
        assert!(marker.set(true).await);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }

    #[tokio::test]
    async fn removing_the_marker_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let path = marker_in(root.path());
        let marker = Marker::spawn(path.clone()).unwrap();
        assert!(marker.set(false).await, "nothing to remove is as wanted");
        assert!(marker.set(true).await);
        assert!(marker.set(false).await);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_link_at_the_markers_name_is_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let path = marker_in(root.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let victim = root.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        let marker = Marker::spawn(path).unwrap();
        assert!(!marker.set(true).await);
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn requests_are_served_in_order_so_the_last_one_wins() {
        let root = tempfile::tempdir().unwrap();
        let path = marker_in(root.path());
        let marker = Marker::spawn(path.clone()).unwrap();
        let (first, second, third) =
            tokio::join!(marker.set(true), marker.set(false), marker.set(true));
        assert!(first && second && third);
        assert!(path.exists());
        assert!(marker.set(false).await);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_directory_of_another_kind_fails_the_write_and_says_so() {
        let root = tempfile::tempdir().unwrap();
        let path = marker_in(root.path());
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::create_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, path.parent().unwrap()).unwrap();
        let marker = Marker::spawn(path).unwrap();
        assert!(!marker.set(true).await);
        assert!(!elsewhere.join("locked").exists());
    }

    #[test]
    fn removing_a_marker_that_is_not_there_succeeds_and_one_that_cannot_go_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(remove(&dir.path().join("none")).is_ok());
        std::fs::create_dir(dir.path().join("held")).unwrap();
        assert!(remove(&dir.path().join("held")).is_err());
    }
}
