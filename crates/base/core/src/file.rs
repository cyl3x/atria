//! Writing a state file so that a crash leaves the old contents or the new.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use tempfile::NamedTempFile;

/// Replaces `path` with `contents`, so a reader never sees half of it.
///
/// The contents go to a synced file in the same directory (mode 0600), which is renamed over
/// `path`. Creates the directory. An empty directory standing where the file belongs is removed
/// first; one with entries is the user's and stays, and the write fails.
///
/// Blocking.
///
/// # Errors
///
/// The operating system's error when the directory or the file can't be written.
pub fn write_file_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    if fs::symlink_metadata(path).is_ok_and(|found| found.is_dir()) {
        fs::remove_dir(path)?;
    }
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn the_directory_is_created_and_the_file_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("state/atria/file.json");
        write_file_atomically(&path, b"one").unwrap();
        write_file_atomically(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }

    #[test]
    fn an_empty_directory_in_its_place_is_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("file.json");
        fs::create_dir(&path).unwrap();
        write_file_atomically(&path, b"{}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{}");
    }

    #[test]
    fn a_directory_with_entries_stays_and_the_write_fails() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("file.json");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("mine"), "x").unwrap();
        assert!(write_file_atomically(&path, b"{}").is_err());
        assert!(path.join("mine").exists());
    }

    #[test]
    fn an_unreadable_file_is_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("file.json");
        fs::write(&path, "x").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        write_file_atomically(&path, b"{}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{}");
    }

    #[test]
    fn a_symlink_is_replaced_and_its_target_left_alone() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, "mine").unwrap();
        let path = dir.path().join("file.json");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        write_file_atomically(&path, b"{}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        assert_eq!(fs::read(&target).unwrap(), b"mine");
    }
}
