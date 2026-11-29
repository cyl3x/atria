//! Leases: a temporary override of a setting that restores only what it changed.
//!
//! A [`Lease`] records what a service wrote (`applied`), what the setting held before (`restore`)
//! and when the override ends. Ending it writes `restore` back, but only while the setting still
//! holds `applied`: a change by anyone else wins, and the lease just goes away. A [`Store`]
//! keeps the lease in a file under `$XDG_STATE_HOME/atria/leases/`, so a restarted shell
//! resumes it. The rules are pure and take the time as an argument; what "the setting holds
//! `applied`" means per setting is the service's.
//!
//! The crate owns no setting and talks to no backend. Services use it from the services runtime.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use atria_core::{error_chain, spawn_blocking};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tracing::{debug, warn};

/// A temporary override of one setting of type `T`.
///
/// Plain data: it is saved as it is and read back after a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lease<T> {
    applied: T,
    restore: T,
    ends_at: Option<SystemTime>,
}

/// What a state publishes about a held lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    /// When the lease ends by itself; `None` for one that lasts until it is released.
    pub ends_at: Option<SystemTime>,
}

impl<T: Clone + PartialEq> Lease<T> {
    /// Takes a lease that sets `applied`, over the setting's `current` value, and over `held`, the
    /// lease there is already.
    ///
    /// What to restore: the earlier lease's `restore` while the setting still holds what that
    /// lease applied, so replacing a lease doesn't make its value the one to go back to;
    /// `current` when the earlier lease lost the setting to someone else, or there is none.
    pub fn take(held: Option<Self>, current: &T, applied: T, ends_at: Option<SystemTime>) -> Self {
        let restore = match held {
            Some(earlier) if earlier.owns(current) => earlier.restore,
            _ => current.clone(),
        };
        Self {
            applied,
            restore,
            ends_at,
        }
    }

    /// Whether the setting, as it reads now, still holds what the lease applied.
    pub fn owns(&self, current: &T) -> bool {
        self.applied == *current
    }

    /// The value the lease applied.
    pub fn applied(&self) -> &T {
        &self.applied
    }

    /// The value the setting held before the lease.
    #[cfg(test)]
    fn restore(&self) -> &T {
        &self.restore
    }

    /// When it ends by itself; `None` while it lasts until released.
    pub fn ends_at(&self) -> Option<SystemTime> {
        self.ends_at
    }

    /// Makes it end at `now`, unless it ends sooner: a release the service can't carry out yet,
    /// which the next [`Lease::expired`] check at the setting's return carries out.
    pub fn end_by(&mut self, now: SystemTime) {
        self.ends_at = Some(self.ends_at.map_or(now, |end| end.min(now)));
    }

    /// Whether its end has come at `now`. A lease without an end never has.
    pub fn expired(&self, now: SystemTime) -> bool {
        self.ends_at.is_some_and(|end| end <= now)
    }

    /// What a state publishes about it.
    pub fn held(&self) -> Held {
        Held {
            ends_at: self.ends_at,
        }
    }

    /// Ends the lease over the setting's `current` value: the value to write back, or `None`
    /// when someone else changed the setting meanwhile and the lease leaves it alone. The value
    /// can equal `current`: the caller skips the write then.
    pub fn end(self, current: &T) -> Option<T> {
        self.owns(current).then_some(self.restore)
    }
}

impl Held {
    /// The end as seconds since the epoch: what a config's `…-ends-at` property holds.
    pub fn ends_at_seconds(&self) -> Option<f64> {
        let end = self.ends_at?.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some(end.as_secs_f64())
    }
}

/// The end of a lease that lasts `duration` from `now`; `None` for a lease without a duration.
pub fn ends_at(now: SystemTime, duration: Option<Duration>) -> Option<SystemTime> {
    now.checked_add(duration?)
}

/// A lease file that can't be read or written. [`Store`] logs it and goes on without the lease or
/// without saving it.
#[derive(Debug, thiserror::Error)]
enum Error {
    /// The file exists but can't be read.
    #[error("reading {path}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: io::Error,
    },
    /// The file isn't a lease of this setting.
    #[error("parsing {path}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: serde_json::Error,
    },
    /// The file can't be written.
    #[error("writing {path}")]
    Write {
        /// The file.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: io::Error,
    },
}

/// Where leases are kept: `leases/` in `atria` under `$XDG_STATE_HOME`, or under
/// `$HOME/.local/state` where that's unset. Relative paths in either don't count, as the XDG base
/// directory specification says. `None` without either.
pub fn leases_dir(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name: &str| {
        env(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let state = absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))?;
    Some(state.join("atria").join("leases"))
}

/// One setting's lease file, written atomically on the blocking pool, so the services runtime never
/// waits on the disk.
#[derive(Debug, Clone)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    /// The store of `setting` (`power-profile`, `do-not-disturb`, `gamma`) in the directory `dir`,
    /// usually [`leases_dir`].
    pub fn new(dir: &Path, setting: &str) -> Self {
        Self {
            path: dir.join(format!("{setting}.json")),
        }
    }

    /// Reads the lease. A missing file is no lease; one that can't be read or parsed is logged and
    /// taken as none, and the next [`save`](Self::save) replaces it.
    pub async fn load<T>(&self) -> Option<Lease<T>>
    where
        T: DeserializeOwned + Send + 'static,
    {
        let path = self.path.clone();
        match spawn_blocking(move || read(&path)).await {
            Ok(Ok(lease)) => lease,
            Ok(Err(error)) => {
                warn!(
                    error = error_chain(&error),
                    "starting without the saved lease"
                );
                None
            }
            Err(join_error) => {
                warn!(%join_error, "reading the saved lease failed, starting without it");
                None
            }
        }
    }

    /// Writes the lease, or removes the file for `None`. A failure is logged; the next change
    /// writes again.
    pub async fn save<T>(&self, lease: Option<Lease<T>>)
    where
        T: Serialize + Send + 'static,
    {
        let path = self.path.clone();
        match spawn_blocking(move || write(&path, lease.as_ref())).await {
            Ok(Ok(())) => debug!(path = %self.path.display(), "saved the lease"),
            Ok(Err(error)) => warn!(error = error_chain(&error), "the lease wasn't saved"),
            Err(join_error) => warn!(%join_error, "the lease wasn't saved"),
        }
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<Lease<T>>, Error> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| Error::Parse {
            path: path.to_owned(),
            source,
        })
}

fn write<T: Serialize>(path: &Path, lease: Option<&Lease<T>>) -> Result<(), Error> {
    let failed = |source| Error::Write {
        path: path.to_owned(),
        source,
    };
    let Some(lease) = lease else {
        return match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(failed(error)),
            _ => Ok(()),
        };
    };
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory).map_err(failed)?;
    let json = serde_json::to_vec(lease).map_err(|error| failed(error.into()))?;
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
    use tempfile::TempDir;

    use super::*;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn ending_restores_what_the_lease_changed() {
        let lease = Lease::take(None, &"balanced", "performance", None);
        assert_eq!(lease.end(&"performance"), Some("balanced"));
    }

    #[test]
    fn a_lease_made_to_end_ends_now_or_sooner() {
        let mut open = Lease::take(None, &false, true, None);
        open.end_by(at(10));
        assert!(open.expired(at(10)) && !open.expired(at(9)));
        let mut due = Lease::take(None, &false, true, Some(at(5)));
        due.end_by(at(10));
        assert_eq!(due.ends_at(), Some(at(5)));
    }

    #[test]
    fn a_change_by_someone_else_wins() {
        let lease = Lease::take(None, &"balanced", "performance", None);
        assert_eq!(lease.end(&"power-saver"), None);
    }

    #[test]
    fn a_lease_expires_at_its_end_and_not_before() {
        let lease = Lease::take(
            None,
            &false,
            true,
            ends_at(at(100), Some(Duration::from_secs(60))),
        );
        assert!(!lease.expired(at(159)));
        assert!(lease.expired(at(160)));
        assert!(lease.expired(at(900)));
    }

    #[test]
    fn a_lease_without_an_end_never_expires() {
        let lease = Lease::take(None, &false, true, ends_at(at(100), None));
        assert!(!lease.expired(at(u64::from(u32::MAX))));
        assert_eq!(lease.held(), Held { ends_at: None });
    }

    #[test]
    fn a_new_lease_over_one_that_still_holds_keeps_the_first_restore() {
        let first = Lease::take(None, &"balanced", "performance", None);
        let second = Lease::take(Some(first), &"performance", "power-saver", None);
        assert_eq!(second.restore(), &"balanced");
        assert_eq!(second.end(&"power-saver"), Some("balanced"));
    }

    #[test]
    fn a_new_lease_over_one_that_lost_the_setting_restores_what_it_found() {
        let first = Lease::take(None, &"balanced", "performance", None);
        let second = Lease::take(Some(first), &"power-saver", "performance", None);
        assert_eq!(second.restore(), &"power-saver");
    }

    #[test]
    fn a_lease_survives_a_restart_through_its_file() {
        let dir = TempDir::new().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let store = Store::new(&dir.path().join("leases"), "power-profile");
            assert_eq!(store.load::<String>().await, None);
            let lease = Lease::take(
                None,
                &"balanced".to_owned(),
                "performance".to_owned(),
                Some(at(5000)),
            );
            store.save(Some(lease.clone())).await;
            assert_eq!(store.load::<String>().await, Some(lease));
            store.save::<String>(None).await;
            assert_eq!(store.load::<String>().await, None);
        });
    }

    #[test]
    fn a_file_that_is_not_a_lease_is_no_lease() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("gamma.json"), "{\"applied\": 1").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let loaded = runtime.block_on(Store::new(dir.path(), "gamma").load::<u32>());
        assert_eq!(loaded, None);
    }

    #[test]
    fn leases_are_under_the_state_home_or_home() {
        let env = |vars: &'static [(&str, &str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        assert_eq!(
            leases_dir(env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")])),
            Some(PathBuf::from("/s/atria/leases"))
        );
        assert_eq!(
            leases_dir(env(&[("XDG_STATE_HOME", "relative"), ("HOME", "/h")])),
            Some(PathBuf::from("/h/.local/state/atria/leases"))
        );
        assert_eq!(leases_dir(env(&[])), None);
    }

    #[test]
    fn a_lease_end_is_published_as_seconds_since_the_epoch() {
        assert_eq!(
            Held {
                ends_at: Some(at(5000))
            }
            .ends_at_seconds(),
            Some(5000.0)
        );
        assert_eq!(Held { ends_at: None }.ends_at_seconds(), None);
        let before = SystemTime::UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(
            Held {
                ends_at: Some(before)
            }
            .ends_at_seconds(),
            None
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_and_a_missing_one_is_not() {
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            read::<u32>(&dir.path().join("none.json")),
            Ok(None)
        ));
        assert!(matches!(read::<u32>(dir.path()), Err(Error::Read { .. })));
    }

    #[test]
    fn removing_a_lease_that_is_not_there_succeeds_and_one_that_cannot_go_fails() {
        let dir = TempDir::new().unwrap();
        assert!(write::<u32>(&dir.path().join("none.json"), None).is_ok());
        fs::create_dir(dir.path().join("held")).unwrap();
        fs::write(dir.path().join("held").join("inside"), "").unwrap();
        assert!(matches!(
            write::<u32>(&dir.path().join("held"), None),
            Err(Error::Write { .. })
        ));
    }
}
