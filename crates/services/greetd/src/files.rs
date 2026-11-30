//! The greeter's file: the choice of the last login, kept across boots. Writes run on tokio's
//! blocking pool; a failure is logged, never an error of the service.

use std::fs;
use std::io;
use std::path::Path;

use atria_core::spawn_blocking;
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
    atria_core::write_file_atomically(path, &serde_json::to_vec(remembered)?)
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

    #[tokio::test]
    async fn a_broken_file_remembers_nothing_and_the_next_save_replaces_it() {
        use std::os::unix::fs::PermissionsExt as _;

        for name in ["wrong shape", "garbage", "50 MB", "directory", "unreadable"] {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("greetd.json");
            match name {
                "wrong shape" => fs::write(&path, "[1, 2]").unwrap(),
                "garbage" => fs::write(&path, b"\x00\xff{{").unwrap(),
                "50 MB" => fs::write(&path, vec![b'x'; 50 * 1024 * 1024]).unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                _ => {
                    fs::write(&path, "{}").unwrap();
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
                }
            }
            assert_eq!(load(&path), Remembered::default(), "{name}");
            save(&path, remembered()).await;
            assert_eq!(load(&path), remembered(), "{name}");
        }
    }
}
