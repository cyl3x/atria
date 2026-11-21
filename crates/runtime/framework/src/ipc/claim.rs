//! The lock that keeps one instance the only one on its Wayland display.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use atria_core::runtime_dir::make_private;
use atria_ipc::Endpoint;
use rustix::fs::OFlags;
use tracing::warn;

use crate::Error;

/// How often taking the lock is tried when its file is replaced in between.
const LOCK_ATTEMPTS: usize = 3;

/// The display's lock, held for as long as the instance runs, with the process id in its file.
/// Dropping it removes the socket and the lock file, then releases the lock.
#[derive(Debug)]
pub(crate) struct Claim {
    /// Held, never read: the lock lasts as long as the file is open.
    _lock: File,
    lock_path: PathBuf,
    socket: PathBuf,
}

impl Claim {
    /// Takes the display's lock, after making the endpoint's directory the user's own (mode
    /// 0700): the socket and the lock file in it must not be another user's to replace.
    pub(crate) fn take(endpoint: &Endpoint) -> Result<Self, Error> {
        make_private(endpoint.dir()).map_err(|source| Error::CreateDir {
            path: endpoint.dir().to_path_buf(),
            source,
        })?;
        let lock_path = endpoint.lock();
        let failed = |source| Error::Lock {
            path: endpoint.lock(),
            source,
        };
        for _ in 0..LOCK_ATTEMPTS {
            let mut lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                // a link in place of the file would send the pid, and the truncation, elsewhere
                .custom_flags(OFlags::NOFOLLOW.bits().cast_signed())
                .open(&lock_path)
                .map_err(failed)?;
            match lock.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    return Err(Error::AlreadyRunning {
                        display: endpoint.display.clone(),
                        pid: read_pid(&lock_path),
                    });
                }
                Err(TryLockError::Error(source)) => return Err(failed(source)),
            }
            // the instance before removes the file before releasing its lock, and a lock on a
            // removed file keeps no one out
            if !is_at(&lock, &lock_path) {
                continue;
            }
            if let Err(error) = write_pid(&mut lock) {
                warn!(
                    path = %lock_path.display(),
                    error = &error as &dyn std::error::Error,
                    "a second instance won't learn this one's process id",
                );
            }
            return Ok(Self {
                _lock: lock,
                lock_path,
                socket: endpoint.socket(),
            });
        }
        Err(failed(io::Error::other(
            "the lock file keeps being replaced",
        )))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // while the lock is still held, so no new instance has made these files its own yet
        for path in [&self.socket, &self.lock_path] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => warn!(
                    path = %path.display(),
                    error = &error as &dyn std::error::Error,
                    "leaving a file behind",
                ),
            }
        }
    }
}

/// Whether `path` is the file `file` has open.
fn is_at(file: &File, path: &Path) -> bool {
    match (file.metadata(), fs::symlink_metadata(path)) {
        (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
        _ => false,
    }
}

fn write_pid(lock: &mut File) -> io::Result<()> {
    lock.set_len(0)?;
    writeln!(lock, "{}", std::process::id())
}

/// The process id the running instance wrote, or `None` before it has written it.
fn read_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn endpoint(root: &TempDir) -> Endpoint {
        Endpoint::new(Some(root.path().into()), Some("wayland-test".into())).unwrap()
    }

    #[test]
    fn a_second_claim_is_refused_with_the_first_ones_pid() {
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(&root);
        let _first = Claim::take(&endpoint).unwrap();
        match Claim::take(&endpoint) {
            Err(Error::AlreadyRunning { display, pid }) => {
                assert_eq!(display, "wayland-test");
                assert_eq!(pid, Some(std::process::id()));
            }
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
        assert_eq!(
            Claim::take(&endpoint).unwrap_err().to_string(),
            format!(
                "atria already runs on wayland-test (pid {})",
                std::process::id()
            )
        );
    }

    #[test]
    fn a_released_claim_can_be_taken_again() {
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(&root);
        drop(Claim::take(&endpoint).unwrap());
        assert!(!endpoint.lock().exists());
        let _again = Claim::take(&endpoint).unwrap();
        assert_eq!(read_pid(&endpoint.lock()), Some(std::process::id()));
    }

    #[test]
    fn a_symlinked_lock_file_is_refused_and_its_target_left_alone() {
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(&root);
        fs::create_dir_all(endpoint.dir()).unwrap();
        let target = root.path().join("keep");
        fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, endpoint.lock()).unwrap();
        assert!(matches!(Claim::take(&endpoint), Err(Error::Lock { .. })));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
    }

    #[test]
    fn a_directory_others_can_reach_is_made_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = TempDir::new().unwrap();
        let endpoint = endpoint(&root);
        fs::create_dir_all(endpoint.dir()).unwrap();
        fs::set_permissions(endpoint.dir(), fs::Permissions::from_mode(0o777)).unwrap();
        let _claim = Claim::take(&endpoint).unwrap();
        let mode = fs::metadata(endpoint.dir()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn a_symlinked_directory_is_refused() {
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(&root);
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(endpoint.dir().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, endpoint.dir()).unwrap();
        assert!(matches!(
            Claim::take(&endpoint),
            Err(Error::CreateDir { .. })
        ));
        assert!(!elsewhere.join("ipc.lock").exists());
    }

    #[test]
    fn a_lock_file_nobody_holds_is_taken_over() {
        // what a crashed instance leaves: the file with its pid, but no lock
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(&root);
        fs::create_dir_all(endpoint.dir()).unwrap();
        fs::write(endpoint.lock(), "4194304999\n").unwrap();
        let _claim = Claim::take(&endpoint).unwrap();
        assert_eq!(read_pid(&endpoint.lock()), Some(std::process::id()));
    }

    #[test]
    fn a_removed_lock_file_is_told_apart() {
        // the instance before removed the lock file between this one opening and locking it
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(&root);
        fs::create_dir_all(endpoint.dir()).unwrap();
        let removed = File::create(endpoint.lock()).unwrap();
        fs::remove_file(endpoint.lock()).unwrap();
        assert!(!is_at(&removed, &endpoint.lock()));
        let _claim = Claim::take(&endpoint).unwrap();
        assert!(is_at(
            &File::open(endpoint.lock()).unwrap(),
            &endpoint.lock()
        ));
        assert_eq!(read_pid(&endpoint.lock()), Some(std::process::id()));
    }
}
