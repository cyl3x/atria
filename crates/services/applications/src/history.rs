//! How often and how recently applications were launched, kept in a file of the state directory.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use atria_core::error_chain;
use serde::{Deserialize, Serialize};

use crate::application::Application;

/// The launches of one application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    count: u32,
    /// Seconds since the Unix epoch.
    last: i64,
}

/// The launches of every application, by desktop file id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct History {
    launches: BTreeMap<String, Record>,
}

impl History {
    /// What `path` holds. A file that isn't there is an empty history; one that can't be read or
    /// understood is logged and treated as empty (the next launch writes it anew). Blocking.
    pub(crate) fn load(path: &Path) -> Self {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(path = %path.display(), error = %error_chain(&error), "launch counts aren't understood, starting over");
                Self::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                tracing::warn!(path = %path.display(), error = %error_chain(&error), "launch counts aren't read, starting over");
                Self::default()
            }
        }
    }

    /// Writes the history to `path` by writing a file beside it and renaming that over it, so a
    /// reader never sees half of it. Blocking.
    ///
    /// # Errors
    ///
    /// The operating system's error when the directory or the file can't be written.
    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        let directory = path
            .parent()
            .filter(|directory| !directory.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(directory)?;
        // 0600, like the other state files: it lists what the user starts, and when
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        temporary.write_all(&serde_json::to_vec(self)?)?;
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// Counts a launch of `id` at `now`.
    pub(crate) fn record(&mut self, id: &str, now: i64) {
        let record = self.launches.entry(id.to_owned()).or_insert(Record {
            count: 0,
            last: now,
        });
        record.count = record.count.saturating_add(1);
        record.last = now;
    }

    /// How often `id` was launched and when last (seconds since the Unix epoch); `(0, 0)` for
    /// never.
    pub(crate) fn launches_of(&self, id: &str) -> (u32, i64) {
        self.launches
            .get(id)
            .map_or((0, 0), |record| (record.count, record.last))
    }

    /// Puts the launches onto the applications they belong to.
    pub(crate) fn apply(&self, applications: &mut [Application]) {
        for application in applications {
            let record = self.launches.get(&application.id);
            application.launches = record.map_or(0, |record| record.count);
            application.last_launch = record.map_or(0, |record| record.last);
        }
    }
}

/// The key of a config's own item in a [`History`]: a separator no id contains keeps two sources
/// apart.
pub(crate) fn item_key(source: &str, id: &str) -> String {
    format!("{source}\u{1f}{id}")
}

/// The wall clock in seconds since the Unix epoch.
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn launches_round_trip_through_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("atria").join("applications.json");
        let mut history = History::default();
        history.record("a.desktop", 100);
        history.record("a.desktop", 200);
        history.record("b.desktop", 150);
        history.save(&path).unwrap();
        assert_eq!(History::load(&path), history);
        assert!(!path.with_extension("json.tmp").exists());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0,
            "only the owner reads the launch history"
        );
        assert_eq!(
            fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1,
            "no temporary file is left"
        );

        let mut applications = vec![Application {
            id: "a.desktop".to_owned(),
            ..Application::default()
        }];
        history.apply(&mut applications);
        assert_eq!(
            (applications[0].launches, applications[0].last_launch),
            (2, 200)
        );
    }

    #[test]
    fn a_missing_or_broken_file_is_an_empty_history() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("applications.json");
        assert_eq!(History::load(&path), History::default());
        fs::write(&path, "{ not json").unwrap();
        assert_eq!(History::load(&path), History::default());
    }

    #[test]
    fn the_clock_is_the_current_time() {
        assert!(now() > 1_700_000_000);
    }
}
