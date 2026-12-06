//! What the programs a config runs cost: runs, lines printed and CPU time, per row.
//!
//! A [`Counted`] row belongs to one program the config runs repeatedly. A [`Process`](super::Process)
//! that carries it counts into it; `msg stats` reads the rows with [`helper_metrics`]. A row is
//! shared by its kind and key and listed while a [`Counted`] of it exists.
//!
//! **Cost:** relaxed atomics, one short lock per run's start and end, nothing on a timer, an
//! increment per line. The CPU of a running process is read from `/proc` only when stats are
//! asked.
//!
//! **CPU:** a finished run's is the difference of `getrusage(RUSAGE_CHILDREN)` around its reap,
//! which includes the descendants it waited for. The reap is synchronous (the pidfd is readable,
//! then `try_wait`); a child reaped by someone else in between is counted with it. A run killed
//! by its limit or by a drop is reaped in the background and its CPU isn't counted.

use std::collections::BTreeSet;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use nix::sys::resource::{UsageWho, getrusage};
use rustix::process::Pid;
use tokio::process::Child;

use super::pid_exited;

/// The most processes one row's running CPU reads: what a program's tree can't grow past.
const MAX_TREE: usize = 256;

/// Which kind of program a row counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HelperKind {
    /// A `Source`'s command.
    Source,
    /// A script global's program.
    Script,
    /// The commands of `Exec.run`.
    Exec,
}

/// What one row counted, as [`helper_metrics`] reads it. CPU is in microseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperMetrics {
    /// What it is called: a command, a global's name.
    pub name: String,
    /// What kind of program it is.
    pub kind: HelperKind,
    /// Processes started.
    pub runs: u64,
    /// Started and not yet reaped.
    pub running: u64,
    /// Lines printed by followed processes, and one for each run that printed.
    pub lines: u64,
    /// CPU time of the finished runs, and of the running ones now, descendants included.
    pub cpu_us: u64,
}

#[derive(Debug)]
struct Row {
    kind: HelperKind,
    name: String,
    runs: AtomicU64,
    running: AtomicU64,
    lines: AtomicU64,
    /// CPU time of the finished runs, in nanoseconds.
    finished_ns: AtomicU64,
    /// The running processes, which stats read the CPU of.
    pids: Mutex<BTreeSet<u32>>,
}

impl Row {
    fn pids(&self) -> std::sync::MutexGuard<'_, BTreeSet<u32>> {
        self.pids.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

type Entry = (HelperKind, u64, Weak<Row>);

/// The rows, in the order they were made.
static ROWS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// A row of the helpers' costs, kept listed by holding it.
#[derive(Debug, Clone)]
pub struct Counted(Arc<Row>);

impl Counted {
    /// The row of `kind` for `key` (two equal keys are one row), made as `name` if none is held.
    #[must_use]
    pub fn shared(kind: HelperKind, key: &impl Hash, name: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let key = hasher.finish();
        let mut rows = ROWS.lock().unwrap_or_else(PoisonError::into_inner);
        rows.retain(|(_, _, row)| row.strong_count() > 0);
        if let Some(row) = rows
            .iter()
            .find(|(known, at, _)| *known == kind && *at == key)
            .and_then(|(_, _, row)| row.upgrade())
        {
            return Self(row);
        }
        let row = Arc::new(Row {
            kind,
            name: name.to_owned(),
            runs: AtomicU64::new(0),
            running: AtomicU64::new(0),
            lines: AtomicU64::new(0),
            finished_ns: AtomicU64::new(0),
            pids: Mutex::new(BTreeSet::new()),
        });
        rows.push((kind, key, Arc::downgrade(&row)));
        Self(row)
    }

    /// Counts a process that was started, `pid` its id.
    #[must_use]
    pub fn start(&self, pid: Option<u32>) -> Run {
        self.0.runs.fetch_add(1, Ordering::Relaxed);
        self.0.running.fetch_add(1, Ordering::Relaxed);
        if let Some(pid) = pid {
            self.0.pids().insert(pid);
        }
        Run {
            row: Arc::clone(&self.0),
            pid,
            done: AtomicBool::new(false),
        }
    }
}

/// A started process of a row, until it is reaped or dropped.
#[derive(Debug)]
pub struct Run {
    row: Arc<Row>,
    pid: Option<u32>,
    done: AtomicBool,
}

impl Run {
    /// Counts `count` lines printed.
    pub fn lines(&self, count: u64) {
        self.row.lines.fetch_add(count, Ordering::Relaxed);
    }

    /// Ends the run: it isn't running any more, and `cpu_ns` is its CPU time if known.
    fn finish(&self, cpu_ns: Option<u64>) {
        if self.done.swap(true, Ordering::Relaxed) {
            return;
        }
        // under the lock the readers take, so a read sees the process running or its time
        // counted, not both
        let mut pids = self.row.pids();
        if let Some(pid) = self.pid {
            pids.remove(&pid);
        }
        if let Some(cpu_ns) = cpu_ns {
            self.row.finished_ns.fetch_add(cpu_ns, Ordering::Relaxed);
        }
        drop(pids);
        self.row.running.fetch_sub(1, Ordering::Relaxed);
    }

    /// Waits for the process to end, reaps it and counts its CPU time.
    ///
    /// # Errors
    ///
    /// Whatever [`Child::wait`] reports.
    pub async fn reap(&self, child: &mut Child) -> io::Result<ExitStatus> {
        let leader = self.pid.and_then(|pid| i32::try_from(pid).ok());
        if let Some(pid) = leader.and_then(Pid::from_raw)
            && pid_exited(pid).await
        {
            let before = children_cpu_ns();
            if let Ok(Some(status)) = child.try_wait() {
                let cpu = children_cpu_ns()
                    .zip(before)
                    .map(|(after, before)| after.saturating_sub(before));
                self.finish(cpu);
                return Ok(status);
            }
        }
        let status = child.wait().await;
        self.finish(None);
        status
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.finish(None);
    }
}

/// CPU time of every child this process reaped so far, user and system, in nanoseconds.
fn children_cpu_ns() -> Option<u64> {
    let usage = getrusage(UsageWho::RUSAGE_CHILDREN).ok()?;
    let micros = |time: nix::sys::time::TimeVal| {
        u64::try_from(time.tv_sec())
            .unwrap_or(0)
            .saturating_mul(1_000_000)
            .saturating_add(u64::try_from(time.tv_usec()).unwrap_or(0))
    };
    Some(
        micros(usage.user_time())
            .saturating_add(micros(usage.system_time()))
            .saturating_mul(1000),
    )
}

/// The rows' counts now, in the order the rows were made; a row nothing holds is gone.
#[must_use]
pub fn helper_metrics() -> Vec<HelperMetrics> {
    let rows: Vec<Arc<Row>> = {
        let mut rows = ROWS.lock().unwrap_or_else(PoisonError::into_inner);
        rows.retain(|(_, _, row)| row.strong_count() > 0);
        rows.iter()
            .filter_map(|(_, _, row)| row.upgrade())
            .collect()
    };
    rows.iter()
        .map(|row| {
            let cpu_ns = {
                let pids = row.pids();
                let finished = row.finished_ns.load(Ordering::Relaxed);
                finished.saturating_add(tree_cpu_ns(pids.iter().copied()))
            };
            HelperMetrics {
                name: row.name.clone(),
                kind: row.kind,
                runs: row.runs.load(Ordering::Relaxed),
                running: row.running.load(Ordering::Relaxed),
                lines: row.lines.load(Ordering::Relaxed),
                cpu_us: cpu_ns / 1000,
            }
        })
        .collect()
}

/// CPU time of the processes `roots` and their descendants, in nanoseconds, at most
/// [`MAX_TREE`] of them; a process that is gone or can't be read counts nothing.
fn tree_cpu_ns(roots: impl IntoIterator<Item = u32>) -> u64 {
    let ticks = rustix::param::clock_ticks_per_second().max(1);
    let mut todo: Vec<u32> = roots.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut total = 0_u64;
    while let Some(pid) = todo.pop() {
        if seen.len() >= MAX_TREE || !seen.insert(pid) {
            continue;
        }
        total = total.saturating_add(stat_ticks(pid).unwrap_or(0));
        todo.extend(children(pid));
    }
    total.saturating_mul(1_000_000_000 / ticks)
}

/// `utime + stime + cutime + cstime` of `pid`, in clock ticks.
fn stat_ticks(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    cpu_ticks(&stat)
}

/// The CPU ticks of a `/proc/<pid>/stat` line: fields 14 to 17, after the command name, which
/// may hold spaces and parentheses.
fn cpu_ticks(stat: &str) -> Option<u64> {
    let (_, after) = stat.rsplit_once(')')?;
    // field 3 is the first after the name: field 14 is the 12th of these
    let fields = after.split_whitespace().skip(11).take(4);
    let mut total = 0_u64;
    let mut count = 0;
    for field in fields {
        total = total.saturating_add(field.parse::<u64>().ok()?);
        count += 1;
    }
    (count == 4).then_some(total)
}

/// The processes `pid`'s threads started that are still alive.
fn children(pid: u32) -> Vec<u32> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .filter_map(Result::ok)
        .map(|task| task.path().join("children"))
        .filter_map(|path| fs::read_to_string(path).ok())
        .flat_map(|text| {
            text.split_whitespace()
                .filter_map(|child| child.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .take(MAX_TREE)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cpu_ticks_are_fields_14_to_17_whatever_the_name() {
        let tail = "S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18";
        assert_eq!(
            cpu_ticks(&format!("42 (sh) {tail}")),
            Some(11 + 12 + 13 + 14)
        );
        assert_eq!(
            cpu_ticks(&format!("42 (a b) (c) {tail}")),
            Some(11 + 12 + 13 + 14)
        );
    }

    #[test]
    fn a_short_or_garbled_stat_counts_nothing() {
        for stat in [
            "",
            "42",
            "42 (sh)",
            "42 (sh) S 1 2",
            "42 (sh) S 1 2 3 4 5 6 7 8 9 10 11 x y z w",
        ] {
            assert_eq!(cpu_ticks(stat), None, "{stat:?}");
        }
        assert_eq!(stat_ticks(u32::MAX), None);
        assert_eq!(tree_cpu_ns([u32::MAX]), 0);
    }

    #[test]
    fn a_row_is_shared_by_its_key_and_gone_with_its_last_holder() {
        let first = Counted::shared(HelperKind::Script, &"rows-shared", "one");
        let again = Counted::shared(HelperKind::Script, &"rows-shared", "ignored");
        let other = Counted::shared(HelperKind::Exec, &"rows-shared", "two");
        drop(first.start(None));
        let rows: Vec<_> = helper_metrics()
            .into_iter()
            .filter(|row| row.name == "one" || row.name == "two")
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows.iter()
                .find(|row| row.name == "one")
                .map(|row| row.runs),
            Some(1)
        );
        drop((first, again, other));
        assert!(
            helper_metrics()
                .iter()
                .all(|row| row.name != "one" && row.name != "two")
        );
    }
}
