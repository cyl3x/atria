//! The settings file, `$XDG_STATE_HOME/atria/notifications.json`: its format, finding it, and
//! reading and writing it on tokio's blocking pool, so the services runtime never waits on the
//! disk. The notifications themselves aren't in it: the history lives in memory only.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use atria_core::{error_chain, spawn_blocking};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tracing::{debug, warn};

use crate::Error;

/// What the file holds. Missing fields take their defaults and unknown ones are ignored, so a
/// file with more in it, such as a saved history, still reads and the next write drops the rest.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SettingsFile {
    /// The id the next notification gets, so an id an application still holds from before a
    /// restart doesn't name a new notification.
    pub(crate) next_id: u32,
    pub(crate) do_not_disturb: bool,
}

/// The file's usual place: `notifications.json` in `atria` under `$XDG_STATE_HOME`, or under
/// `$HOME/.local/state` where that's unset. Relative paths in either don't count, as the XDG base
/// directory specification says. `None` without either.
pub(crate) fn default_path(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| {
        env(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let state = absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))?;
    Some(state.join("atria").join("notifications.json"))
}

/// Reads the file at `path`. A missing file is the defaults; one that can't be read or parsed
/// is logged and taken as empty, and the next write replaces it.
pub(crate) async fn load(path: &Path) -> SettingsFile {
    let owned = path.to_owned();
    match spawn_blocking(move || read(&owned)).await {
        Ok(Ok(file)) => file,
        Ok(Err(error)) => {
            warn!(
                error = error_chain(&error),
                "starting with the default notification settings"
            );
            SettingsFile::default()
        }
        Err(join_error) => {
            warn!(%join_error, "reading the notification settings failed, starting with the defaults");
            SettingsFile::default()
        }
    }
}

/// Writes `file` to `path`, atomically: a crash leaves the old file or the new one. A failure is
/// logged; the next change writes again.
pub(crate) async fn save(path: &Path, file: SettingsFile) {
    let owned = path.to_owned();
    match spawn_blocking(move || write(&owned, &file)).await {
        Ok(Ok(())) => debug!(path = %path.display(), "saved the notification settings"),
        Ok(Err(error)) => warn!(
            error = error_chain(&error),
            "the notification settings weren't saved"
        ),
        Err(join_error) => warn!(%join_error, "the notification settings weren't saved"),
    }
}

fn read(path: &Path) -> Result<SettingsFile, Error> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            debug!(path = %path.display(), "no notification settings yet");
            return Ok(SettingsFile::default());
        }
        Err(source) => {
            return Err(Error::ReadSettings {
                path: path.to_owned(),
                source,
            });
        }
    };
    serde_json::from_slice(&bytes).map_err(|source| Error::ParseSettings {
        path: path.to_owned(),
        source,
    })
}

fn write(path: &Path, file: &SettingsFile) -> Result<(), Error> {
    let failed = |source| Error::WriteSettings {
        path: path.to_owned(),
        source,
    };
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory).map_err(failed)?;
    let json = serde_json::to_vec(file).map_err(|error| failed(error.into()))?;
    // in the same directory, so the rename can't cross file systems; readable by the user only
    let mut temporary = NamedTempFile::new_in(directory).map_err(failed)?;
    temporary.write_all(&json).map_err(failed)?;
    temporary.as_file().sync_all().map_err(failed)?;
    temporary
        .persist(path)
        .map_err(|error| failed(error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use tempfile::TempDir;

    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn the_file_is_under_the_state_home_or_home() {
        assert_eq!(
            default_path(env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")])),
            Some(PathBuf::from("/s/atria/notifications.json"))
        );
        assert_eq!(
            default_path(env(&[("XDG_STATE_HOME", "relative"), ("HOME", "/h")])),
            Some(PathBuf::from("/h/.local/state/atria/notifications.json"))
        );
        assert_eq!(default_path(env(&[("HOME", "")])), None);
    }

    #[tokio::test]
    async fn a_saved_file_reads_back_and_its_directory_is_created() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("atria/notifications.json");
        save(
            &path,
            SettingsFile {
                next_id: 7,
                do_not_disturb: true,
            },
        )
        .await;
        let file = load(&path).await;
        assert_eq!((file.next_id, file.do_not_disturb), (7, true));
        // nothing left next to it
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_file_with_a_saved_history_reads_its_settings() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("notifications.json");
        fs::write(
            &path,
            r#"{"next_id": 9, "do_not_disturb": true, "notifications": [{"id": 8}]}"#,
        )
        .unwrap();
        let file = load(&path).await;
        assert_eq!((file.next_id, file.do_not_disturb), (9, true));
    }

    #[tokio::test]
    async fn a_missing_or_corrupt_file_is_the_defaults() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("notifications.json");
        assert_eq!(load(&path).await.next_id, 0);
        fs::write(&path, "{\"next_id\": 5, \"notifications\": [").unwrap();
        assert_eq!(load(&path).await.next_id, 0);
        assert_matches!(read(&path), Err(Error::ParseSettings { .. }));
    }
}
