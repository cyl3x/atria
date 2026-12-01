//! The pool: one worker per session, each taking the next job whenever its session is free.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::sched::{Attempt, Job, Scheduler};

/// What runs a job in a session.
pub trait Exec: Send + Sync + 'static {
    /// The attempt, or `None` when the run was cancelled before it ended.
    fn run(&self, session: &str, job: &Job) -> impl Future<Output = Option<Attempt>> + Send;
}

/// When the pool stops taking jobs: the run is cancelled, or the runtime tmpfs is too full.
pub struct Stop {
    pub cancel: CancellationToken,
    usage: Box<dyn Fn() -> Option<u64> + Send + Sync>,
    limit: u64,
    /// The usage that stopped it, 0 while nothing did.
    full: AtomicU64,
}

impl std::fmt::Debug for Stop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Stop")
            .field("limit", &self.limit)
            .field("full", &self.full)
            .finish_non_exhaustive()
    }
}

impl Stop {
    /// `usage` reads the tmpfs' use in percent; a pool stops at `limit` percent.
    pub fn new(
        cancel: CancellationToken,
        usage: impl Fn() -> Option<u64> + Send + Sync + 'static,
        limit: u64,
    ) -> Self {
        Self {
            cancel,
            usage: Box::new(usage),
            limit,
            full: AtomicU64::new(0),
        }
    }

    /// Whether no job may start. Each call reads the tmpfs until it has been found full.
    pub fn stopped(&self) -> bool {
        if self.cancel.is_cancelled() {
            return true;
        }
        if self.full.load(Ordering::Relaxed) != 0 {
            return true;
        }
        match (self.usage)() {
            Some(percent) if over(percent, self.limit) => {
                self.full.store(percent, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// The tmpfs use that stopped the pool, if it did.
    pub fn full(&self) -> Option<u64> {
        Some(self.full.load(Ordering::Relaxed)).filter(|percent| *percent != 0)
    }
}

pub fn over(percent: u64, limit: u64) -> bool {
    percent >= limit
}

/// The share of a filesystem in use, rounded up as `df` does: `(blocks - free) / (blocks - free +
/// available)`.
pub fn usage_percent(blocks: u64, free: u64, available: u64) -> u64 {
    let used = blocks.saturating_sub(free);
    let total = used.saturating_add(available);
    if total == 0 {
        return 0;
    }
    used.saturating_mul(100).div_ceil(total)
}

/// The use of the tmpfs at `path`, in percent; none on any other filesystem (the Nix sandbox keeps
/// its runtime directory in the build directory, whose disk is not this run's to guard).
pub fn tmpfs_usage(path: &Path) -> Option<u64> {
    /// `TMPFS_MAGIC` of `statfs(2)`.
    const TMPFS: u64 = 0x0102_1994;
    let kind = rustix::fs::statfs(path).ok()?.f_type;
    if u64::try_from(kind).ok()? != TMPFS {
        return None;
    }
    let stat = rustix::fs::statvfs(path).ok()?;
    Some(usage_percent(stat.f_blocks, stat.f_bfree, stat.f_bavail))
}

fn lock(scheduler: &Mutex<Scheduler>) -> MutexGuard<'_, Scheduler> {
    scheduler.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs the scheduler's jobs, one at a time in each of `sessions`, until none is left or `stop`
/// says so. With `alone`, only the jobs that want the machine to themselves, in the first session.
pub async fn drain<E: Exec>(
    exec: &Arc<E>,
    scheduler: &Arc<Mutex<Scheduler>>,
    sessions: &[String],
    stop: &Arc<Stop>,
    alone: bool,
) {
    let mut workers = JoinSet::new();
    for session in sessions.iter().take(if alone { 1 } else { usize::MAX }) {
        let (exec, scheduler, stop, session) = (
            Arc::clone(exec),
            Arc::clone(scheduler),
            Arc::clone(stop),
            session.clone(),
        );
        workers.spawn(async move {
            while !stop.stopped() {
                let job = {
                    let mut scheduler = lock(&scheduler);
                    if alone {
                        scheduler.take_alone()
                    } else {
                        scheduler.take()
                    }
                };
                let Some(job) = job else { break };
                let Some(attempt) = exec.run(&session, &job).await else {
                    break;
                };
                lock(&scheduler).done(&job, attempt);
            }
        });
    }
    while workers.join_next().await.is_some() {}
}

/// The directory of a test's evidence under `artefacts`.
pub fn evidence_dir(artefacts: &Path, suite: &str, test: &str, attempt: usize) -> PathBuf {
    let test = test.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "-");
    artefacts
        .join(suite.replace(':', "-"))
        .join(test)
        .join(format!("attempt-{attempt}"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::*;
    use crate::sched::{Verdict, test_verdict};

    /// Runs each test with the verdicts scripted for it, and notes which session took it.
    struct Script {
        /// `(test, results of its attempts in order)`; true passes
        results: Vec<Vec<bool>>,
        seen: Mutex<Vec<(usize, String)>>,
        calls: Vec<AtomicUsize>,
    }

    impl Script {
        fn new(results: Vec<Vec<bool>>) -> Arc<Self> {
            let calls = results.iter().map(|_| AtomicUsize::new(0)).collect();
            Arc::new(Self {
                results,
                seen: Mutex::new(Vec::new()),
                calls,
            })
        }
    }

    impl Exec for Script {
        fn run(&self, session: &str, job: &Job) -> impl Future<Output = Option<Attempt>> + Send {
            let nth = self.calls[job.test].fetch_add(1, Ordering::SeqCst);
            let ok = self.results[job.test].get(nth).copied().unwrap_or(true);
            self.seen
                .lock()
                .expect("lock")
                .push((job.test, session.to_owned()));
            let attempt = Attempt {
                ok,
                budget: false,
                alone: job.alone,
                secs: 0.0,
                session: session.to_owned(),
                note: None,
                evidence: None,
            };
            async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                Some(attempt)
            }
        }
    }

    fn never_full() -> Arc<Stop> {
        Arc::new(Stop::new(CancellationToken::new(), || Some(10), 80))
    }

    fn sessions(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("s{i}")).collect()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn every_session_takes_tests_while_there_are_any() {
        let script = Script::new(vec![vec![true]; 6]);
        let scheduler = Arc::new(Mutex::new(Scheduler::new(6, 1, true)));
        scheduler.lock().expect("lock").enqueue(&[0, 1, 2, 3, 4, 5]);
        drain(&script, &scheduler, &sessions(3), &never_full(), false).await;
        let seen = script.seen.lock().expect("lock");
        assert_eq!(seen.len(), 6);
        for session in sessions(3) {
            assert_eq!(
                seen.iter().filter(|(_, taken)| *taken == session).count(),
                2,
                "{session} took its share"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failure_is_retried_once_and_comes_out_flaky() {
        let script = Script::new(vec![vec![true], vec![false, true], vec![false, false]]);
        let scheduler = Arc::new(Mutex::new(Scheduler::new(3, 1, true)));
        scheduler.lock().expect("lock").enqueue(&[0, 1, 2]);
        drain(&script, &scheduler, &sessions(2), &never_full(), false).await;
        let scheduler = scheduler.lock().expect("lock");
        let verdicts: Vec<Verdict> = scheduler
            .attempts()
            .iter()
            .map(|runs| test_verdict(runs, true))
            .collect();
        assert_eq!(verdicts, [Verdict::Passed, Verdict::Flaky, Verdict::Failed]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn nothing_starts_once_the_tmpfs_is_at_the_limit() {
        let script = Script::new(vec![vec![true]; 4]);
        let scheduler = Arc::new(Mutex::new(Scheduler::new(4, 1, true)));
        scheduler.lock().expect("lock").enqueue(&[0, 1, 2, 3]);
        let reads = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&reads);
        let stop = Arc::new(Stop::new(
            CancellationToken::new(),
            move || {
                Some(if counted.fetch_add(1, Ordering::SeqCst) < 2 {
                    50
                } else {
                    81
                })
            },
            80,
        ));
        drain(&script, &scheduler, &sessions(1), &stop, false).await;
        assert_eq!(script.seen.lock().expect("lock").len(), 2);
        assert_eq!(stop.full(), Some(81));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_cancelled_run_starts_nothing() {
        let script = Script::new(vec![vec![true]; 2]);
        let scheduler = Arc::new(Mutex::new(Scheduler::new(2, 1, true)));
        scheduler.lock().expect("lock").enqueue(&[0, 1]);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let stop = Arc::new(Stop::new(cancel, || Some(0), 80));
        drain(&script, &scheduler, &sessions(2), &stop, false).await;
        assert!(script.seen.lock().expect("lock").is_empty());
        assert_eq!(stop.full(), None);
    }

    #[test]
    fn only_a_tmpfs_is_guarded() {
        assert_eq!(tmpfs_usage(Path::new("/proc")), None);
    }

    #[test]
    fn the_usage_rounds_up_like_df() {
        assert_eq!(usage_percent(1000, 990, 990), 1);
        assert_eq!(usage_percent(1000, 200, 200), 80);
        assert_eq!(usage_percent(1000, 199, 199), 81);
        assert_eq!(usage_percent(0, 0, 0), 0);
        assert!(!over(79, 80));
        assert!(over(80, 80));
    }

    #[test]
    fn the_evidence_of_an_attempt_has_a_path_of_plain_names() {
        let dir = evidence_dir(Path::new("/a"), "atria:e2e", "x::y z", 2);
        assert_eq!(dir, Path::new("/a/atria-e2e/x--y-z/attempt-2"));
    }
}
