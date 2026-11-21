//! The greeter's file: the choice of the last login, kept across boots. Writes run on tokio's
//! blocking pool; a failure is logged, never an error of the service.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use atria_core::spawn_blocking;
use tempfile::NamedTempFile;
use tracing::{debug, warn};

use crate::state::Remembered;

/// Reads the remembered choice from `path`, blocking. A missing file remembers nothing; one that
/// can't be read or parsed is logged and remembers nothing, and the next login replaces it.
pub(crate) fn load(path: &Path) -> Remembered {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Remembered::default(),
        Err(error) => {
            warn!(file = %path.display(), %error, "can't read the last login");
            return Remembered::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        warn!(file = %path.display(), %error, "can't parse the last login");
        Remembered::default()
    })
}

/// Writes `remembered` to `path`, atomically and synced: the greeter exits right after, and a
/// power cut must leave the old file or the new one.
pub(crate) async fn save(path: &Path, remembered: Remembered) {
    let owned = path.to_owned();
    match spawn_blocking(move || write(&owned, &remembered)).await {
        Ok(Ok(())) => debug!(file = %path.display(), "remembered the login"),
        Ok(Err(error)) => warn!(file = %path.display(), %error, "can't remember the login"),
        Err(join_error) => warn!(%join_error, "can't remember the login"),
    }
}

fn write(path: &Path, remembered: &Remembered) -> io::Result<()> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;
    let json = serde_json::to_vec(remembered)?;
    // in the same directory, so the rename can't cross file systems
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(&json)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::state::{LastSession, SessionId, UserName};

    fn remembered() -> Remembered {
        Remembered {
            user: Some(UserName("alice".into())),
            sessions: vec![LastSession {
                user: UserName("alice".into()),
                session: SessionId("sway".into()),
            }],
        }
    }

    #[tokio::test]
    async fn a_saved_choice_reads_back_and_its_directory_is_created() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("state/atria/greetd.json");
        save(&path, remembered()).await;
        assert_eq!(load(&path), remembered());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"user":"alice","sessions":[{"user":"alice","session":"sway"}]}"#
        );
    }

    #[test]
    fn a_file_with_a_single_session_key_remembers_its_user_only() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("greetd.json");
        fs::write(&path, r#"{"user":"alice","session":"sway"}"#).unwrap();
        assert_eq!(
            load(&path),
            Remembered {
                user: Some(UserName("alice".into())),
                sessions: Vec::new(),
            }
        );
    }

    #[test]
    fn a_missing_corrupt_or_partial_file_remembers_what_it_can() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("greetd.json");
        assert_eq!(load(&path), Remembered::default());
        fs::write(&path, "{").unwrap();
        assert_eq!(load(&path), Remembered::default());
        fs::write(&path, r#"{"user":"alice"}"#).unwrap();
        assert_eq!(
            load(&path),
            Remembered {
                sessions: Vec::new(),
                ..remembered()
            }
        );
    }
}
