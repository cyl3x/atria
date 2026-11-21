//! Waiting for methods that aren't usable to become usable, without a timer.

use std::path::PathBuf;

use atria_core::{Detail, FileWatch, FileWatchError};

use crate::Error;

/// Resolves once `usable` holds: at once, or after a change in `directories`, which a directory
/// that doesn't exist is watched through its nearest parent that does. Never resolves while
/// nothing can be watched.
///
/// # Errors
///
/// [`Error::Watch`] when inotify can't be set up or read.
pub(crate) async fn until_usable(
    directories: &[PathBuf],
    usable: impl Fn() -> Result<(), String>,
) -> Result<(), Error> {
    loop {
        let mut watch = FileWatch::new().map_err(Error::Watch)?;
        let mut watching = false;
        for directory in directories {
            watching |= watch
                .add_entries(directory, Detail::Names)
                .or_else(|_| watch.add_name(directory, Detail::Names))
                .is_ok();
        }
        // checked after the watches are placed, so a file created in between isn't missed
        if usable().is_ok() {
            return Ok(());
        }
        if !watching {
            return std::future::pending().await;
        }
        match watch.changed().await {
            // a directory that went away is a reason to look again, like any other change
            Ok(()) | Err(FileWatchError::Ended { .. }) => {}
            Err(error) => return Err(Error::Watch(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn needs(file: PathBuf) -> impl Fn() -> Result<(), String> {
        move || {
            file.is_file()
                .then_some(())
                .ok_or_else(|| "no file".to_owned())
        }
    }

    #[tokio::test]
    async fn a_file_in_a_missing_directory_makes_it_usable() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("pam.d");
        let file = directory.join("service");
        let directories = vec![directory.clone()];
        let usable = needs(file.clone());
        let waiting = tokio::spawn(async move { until_usable(&directories, usable).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        std::fs::create_dir(&directory).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        std::fs::write(&file, "").unwrap();
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_usable_one_resolves_at_once() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("service");
        std::fs::write(&file, "").unwrap();
        until_usable(&[root.path().to_owned()], needs(file))
            .await
            .unwrap();
    }
}
