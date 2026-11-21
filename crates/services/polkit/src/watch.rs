//! Waiting for polkit's helper to appear, without a timer.

use atria_core::{Detail, FileWatch, FileWatchError};

use crate::Error;
use crate::helper::Helper;

/// Resolves once `helper` is usable: at once, or after a change in the directories it could appear
/// in. Never resolves for a helper none of whose directories exist.
///
/// # Errors
///
/// [`Error::Watch`] when inotify can't be set up or read.
pub(crate) async fn until_usable(helper: &Helper) -> Result<(), Error> {
    loop {
        let mut watch = FileWatch::new().map_err(Error::Watch)?;
        let mut watching = false;
        for directory in helper.watched_directories() {
            // a directory that isn't there is created in its parent
            watching |= watch
                .add_entries(&directory, Detail::Attributes)
                .or_else(|_| watch.add_name(&directory, Detail::Attributes))
                .is_ok();
        }
        // checked after the watches are placed, so a file created in between isn't missed
        if helper.usable().is_ok() {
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

    #[tokio::test]
    async fn a_program_in_a_missing_directory_makes_it_usable() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("helpers");
        let program = directory.join("helper");
        let helper = Helper::Program(program.clone());
        let waiting = tokio::spawn(async move { until_usable(&helper).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        std::fs::create_dir(&directory).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished());
        std::fs::write(&program, "").unwrap();
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_usable_helper_resolves_at_once() {
        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("helper");
        std::fs::write(&program, "").unwrap();
        until_usable(&Helper::Program(program)).await.unwrap();
    }
}
