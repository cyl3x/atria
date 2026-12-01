//! The sessions under one root: which run, which stopped and what they take, and the pruning of
//! stopped ones that keeps the runtime tmpfs, which the live desktop shares, from filling.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::Error;
use crate::session::{Session, valid_name};

/// A session changed in the last five minutes is left alone: another `start` may be setting it up
/// before its pid file exists.
pub const GRACE: Duration = Duration::from_secs(300);
/// What the stopped sessions keep, in MiB, unless `HEADLESS_KEEP_MB` says another number.
pub const KEEP_MB: u64 = 256;
/// `start` refuses to run with less free than this.
pub const MIN_FREE_KB: u64 = 64 * 1024;

/// What a session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Stopped,
    /// Processes carry the marker of a directory that is gone.
    Orphaned,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Orphaned => "orphaned",
        }
    }
}

/// A line of `headless list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub state: State,
    pub mib: u64,
}

/// A stopped session as the pruning sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stopped {
    pub name: String,
    /// Seconds since the epoch of its last change.
    pub last: u64,
    pub kb: u64,
}

/// The size `du -sk` reports: allocated blocks, links not followed.
pub(crate) fn disk_kb(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    let mut kb = meta.blocks().div_ceil(2);
    if meta.is_dir()
        && let Ok(entries) = fs::read_dir(path)
    {
        for entry in entries.flatten() {
            kb += disk_kb(&entry.path());
        }
    }
    kb
}

/// The newest change in a directory and what is directly under it and one level further (`find
/// -maxdepth 2`), in seconds since the epoch.
fn last_change(dir: &Path) -> u64 {
    fn seconds(path: &Path) -> u64 {
        fs::symlink_metadata(path)
            .ok()
            .and_then(|meta| u64::try_from(meta.mtime()).ok())
            .unwrap_or(0)
    }
    let mut last = seconds(dir);
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            last = last.max(seconds(&entry.path()));
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && let Ok(inner) = fs::read_dir(entry.path())
            {
                for item in inner.flatten() {
                    last = last.max(seconds(&item.path()));
                }
            }
        }
    }
    last
}

/// Which stopped sessions to delete: the oldest first, while together they exceed `keep_kb`.
/// One changed less than `grace` before `now` is not a candidate.
pub fn prune_plan(candidates: &[Stopped], keep_kb: u64, now: u64, grace: Duration) -> Vec<String> {
    let mut old: Vec<&Stopped> = candidates
        .iter()
        .filter(|stopped| now.saturating_sub(stopped.last) >= grace.as_secs())
        .collect();
    old.sort_by(|a, b| a.last.cmp(&b.last).then_with(|| a.name.cmp(&b.name)));
    let mut total: u64 = old.iter().map(|stopped| stopped.kb).sum();
    let mut plan = Vec::new();
    for stopped in old {
        if total <= keep_kb {
            break;
        }
        total = total.saturating_sub(stopped.kb);
        plan.push(stopped.name.clone());
    }
    plan
}

/// `HEADLESS_KEEP_MB` in KiB; a value that is not a number is the default.
pub fn keep_kb(setting: Option<&str>) -> u64 {
    setting
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(KEEP_MB)
        .saturating_mul(1024)
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The names of the session directories under `root`.
fn directories(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

impl Session {
    /// Whether the session in `name` has a compositor or processes. A directory with a marker
    /// process is never stopped, whatever its pid files say.
    fn other_is_running(&self, name: &str) -> bool {
        let Ok(other) = Session::new(self.root(), name) else {
            return false;
        };
        let other = other.with_proc_root_of(self);
        let has_pid_file = ["sway.pid", "hyprland.pid", "niri.pid"]
            .iter()
            .any(|name| other.dir().join(name).exists());
        (has_pid_file && other.running()) || !other.pids().is_empty()
    }

    fn with_proc_root_of(mut self, other: &Session) -> Self {
        self.procs = other.procs.clone();
        self
    }

    /// Every session under the root: name, state and size; then the ones with processes and no
    /// directory.
    pub fn list(&self) -> Vec<Entry> {
        let marked = self.procs.marked();
        let mut entries = Vec::new();
        let names = directories(self.root());
        for name in &names {
            let state = if self.other_is_running(name) {
                State::Running
            } else {
                State::Stopped
            };
            let kb = disk_kb(&self.root().join(name));
            entries.push(Entry {
                name: name.clone(),
                state,
                mib: kb.div_ceil(1024),
            });
        }
        let mut orphans = BTreeSet::new();
        for (_, dir) in &marked {
            let name = dir.file_name().and_then(|name| name.to_str());
            if dir.parent() == Some(self.root())
                && let Some(name) = name
                && valid_name(name)
                && !names.iter().any(|known| known == name)
            {
                orphans.insert(name.to_owned());
            }
        }
        for name in orphans {
            entries.push(Entry {
                name,
                state: State::Orphaned,
                mib: 0,
            });
        }
        entries
    }

    /// The stopped sessions other than this one that the pruning may delete.
    fn stopped(&self) -> Vec<Stopped> {
        directories(self.root())
            .into_iter()
            .filter(|name| name != self.name() && !self.other_is_running(name))
            .map(|name| {
                let dir = self.root().join(&name);
                Stopped {
                    last: last_change(&dir),
                    kb: disk_kb(&dir),
                    name,
                }
            })
            .collect()
    }

    /// Deletes the oldest stopped sessions while they exceed the cap; the names it deleted.
    pub(crate) fn prune(&self, keep_kb: u64) -> Vec<String> {
        let plan = prune_plan(&self.stopped(), keep_kb, now(), GRACE);
        let mut pruned = Vec::new();
        for name in plan {
            // no process carries the marker of what is deleted; a session may have started since
            // the listing
            let dir = self.root().join(&name);
            if self.procs.of(&dir).is_empty() {
                crate::lifecycle::remove_short_runtime(&dir);
                if fs::remove_dir_all(&dir).is_ok() {
                    pruned.push(name);
                }
            }
        }
        pruned
    }

    /// Refuses with [`Error::NoSpace`] when the filesystem of the root has less than 64 MiB free.
    pub(crate) fn require_free_space(&self) -> Result<(), Error> {
        let Ok(stat) = rustix::fs::statvfs(self.root()) else {
            return Ok(());
        };
        let free_kb = stat.f_bavail.saturating_mul(stat.f_frsize) / 1024;
        if free_kb >= MIN_FREE_KB {
            Ok(())
        } else {
            Err(Error::NoSpace {
                free_mib: free_kb / 1024,
                root: self.root().to_path_buf(),
            })
        }
    }
}

/// What `start` says on stderr about the stopped sessions it pruned.
pub fn pruned_note(pruned: &[String]) -> String {
    let keep = std::env::var("HEADLESS_KEEP_MB").unwrap_or_else(|_unset| KEEP_MB.to_string());
    format!(
        "headless: pruned {} stopped sessions ({}), the stopped ones keep at most {keep} MiB",
        pruned.len(),
        pruned.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stopped(name: &str, last: u64, kb: u64) -> Stopped {
        Stopped {
            name: name.to_owned(),
            last,
            kb,
        }
    }

    #[test]
    fn the_oldest_go_first_while_the_rest_exceed_the_cap() {
        let all = [
            stopped("c", 3000, 100),
            stopped("a", 1000, 100),
            stopped("b", 2000, 100),
        ];
        // 300 KiB kept at 150: a goes (200 left), then b (100 left)
        assert_eq!(prune_plan(&all, 150, 100_000, GRACE), ["a", "b"]);
        assert_eq!(prune_plan(&all, 300, 100_000, GRACE), Vec::<String>::new());
        assert_eq!(prune_plan(&all, 0, 100_000, GRACE), ["a", "b", "c"]);
    }

    #[test]
    fn a_session_changed_in_the_last_five_minutes_stays() {
        let all = [stopped("old", 1000, 100), stopped("fresh", 99_800, 500)];
        assert_eq!(prune_plan(&all, 0, 100_000, GRACE), ["old"]);
        // exactly five minutes is old enough
        let edge = [stopped("edge", 99_700, 100)];
        assert_eq!(prune_plan(&edge, 0, 100_000, GRACE), ["edge"]);
        let young = [stopped("young", 99_701, 100)];
        assert_eq!(prune_plan(&young, 0, 100_000, GRACE), Vec::<String>::new());
    }

    #[test]
    fn a_fresh_session_does_not_count_toward_the_cap() {
        let all = [stopped("old", 1000, 100), stopped("fresh", 99_900, 900)];
        // the cap is over the candidates only: 100 KiB are under 150
        assert_eq!(prune_plan(&all, 150, 100_000, GRACE), Vec::<String>::new());
    }

    #[test]
    fn the_cap_is_a_number_of_mib_or_the_default() {
        assert_eq!(keep_kb(None), 256 * 1024);
        assert_eq!(keep_kb(Some("10")), 10 * 1024);
        assert_eq!(keep_kb(Some("ten")), 256 * 1024);
        assert_eq!(keep_kb(Some("")), 256 * 1024);
    }

    #[test]
    fn a_directory_without_a_process_is_stopped_and_one_with_a_marker_runs() {
        let root = tempfile::tempdir().expect("tempdir");
        let proc = tempfile::tempdir().expect("tempdir");
        fs::create_dir(root.path().join("quiet")).expect("mkdir");
        fs::create_dir(root.path().join("busy")).expect("mkdir");
        let pid = proc.path().join("77");
        fs::create_dir(&pid).expect("mkdir");
        fs::write(pid.join("comm"), "foot\n").expect("comm");
        let marker = format!("ATRIA_TEST_HEADLESS={}/busy\0", root.path().display());
        fs::write(pid.join("environ"), marker).expect("environ");
        let session = Session::new(root.path(), "list")
            .expect("session")
            .with_proc_root(proc.path());
        let entries = session.list();
        let state = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .map(|e| e.state)
        };
        assert_eq!(state("quiet"), Some(State::Stopped));
        assert_eq!(state("busy"), Some(State::Running));
    }

    #[test]
    fn processes_of_a_missing_directory_are_orphaned() {
        let root = tempfile::tempdir().expect("tempdir");
        let proc = tempfile::tempdir().expect("tempdir");
        fs::create_dir(root.path().join("kept")).expect("mkdir");
        let mark = |pid: &str, dir: &Path| {
            let entry = proc.path().join(pid);
            fs::create_dir(&entry).expect("mkdir");
            fs::write(entry.join("comm"), "foot\n").expect("comm");
            fs::write(
                entry.join("environ"),
                format!("ATRIA_TEST_HEADLESS={}\0", dir.display()),
            )
            .expect("environ");
        };
        mark("5", &root.path().join("gone"));
        mark("6", &root.path().join("gone"));
        // a marker outside the root is not this root's business
        mark("7", Path::new("/elsewhere/gone2"));
        let session = Session::new(root.path(), "list")
            .expect("session")
            .with_proc_root(proc.path());
        let entries = session.list();
        assert_eq!(
            entries,
            [
                Entry {
                    name: "kept".into(),
                    state: State::Stopped,
                    // a directory takes a block: `du` rounds up
                    mib: 1
                },
                Entry {
                    name: "gone".into(),
                    state: State::Orphaned,
                    mib: 0
                }
            ]
        );
    }

    #[test]
    fn pruning_keeps_a_directory_a_process_still_names() {
        let root = tempfile::tempdir().expect("tempdir");
        let proc = tempfile::tempdir().expect("tempdir");
        for name in ["old", "held"] {
            let dir = root.path().join(name);
            fs::create_dir(&dir).expect("mkdir");
            fs::write(dir.join("file"), vec![0u8; 64 * 1024]).expect("file");
            // an old change time: the grace is over
            let old = fs::File::open(&dir).expect("open");
            old.set_modified(UNIX_EPOCH + Duration::from_secs(1000))
                .expect("mtime");
            let file = fs::File::open(dir.join("file")).expect("open");
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1000))
                .expect("mtime");
        }
        let entry = proc.path().join("9");
        fs::create_dir(&entry).expect("mkdir");
        fs::write(entry.join("comm"), "foot\n").expect("comm");
        fs::write(
            entry.join("environ"),
            format!("ATRIA_TEST_HEADLESS={}/held\0", root.path().display()),
        )
        .expect("environ");
        let session = Session::new(root.path(), "new")
            .expect("session")
            .with_proc_root(proc.path());
        assert_eq!(session.prune(0), ["old"]);
        assert!(root.path().join("held").exists());
        assert!(!root.path().join("old").exists());
    }
}
