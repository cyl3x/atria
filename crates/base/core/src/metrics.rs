//! What each service costs, as plain counters that are always on, read by `atria msg stats`: the
//! time its task spends being polled, the blocking jobs it runs, and for each of its handlers and
//! work items how often it ran, its CPU time and its wall time.
//!
//! **Rows:** the counters belong to one running service. The runtime registers them when it starts
//! the service and drops them once it has stopped, so no row outlives what it counts. A handler or
//! work item is a row of its service by its static name: keyed items of one name add up in one row,
//! so free-form keys can't grow the table. Blocking jobs that no service's task started count
//! under [`OTHER`] or the static label [`spawn_blocking_as`] names.
//!
//! **Cost:** relaxed atomics. A poll of a service's task costs two [`Instant`] reads (vDSO, about
//! 20 ns each) and a thread-CPU read (a system call, well under a microsecond); a handler, two
//! thread-CPU reads per poll and a short lock when it ends; a blocking job, two clock reads and a
//! thread-CPU read. Nothing runs on a timer, so an idle shell stays idle.
//!
//! **Events:** a source that dispatches many kinds of events at once can count each kind under
//! its own name with an [`EventCounter`]: one relaxed atomic increment per event, no allocation,
//! no lock. The kinds are rows among the service's parts, with their runs and no time.
//!
//! **Attribution** goes through the service's task: a blocking job started from a task the
//! service's calls run on counts for the service too; one started from outside lands under
//! [`OTHER`] unless [`spawn_blocking_as`] names a label.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustix::time::{ClockId, clock_gettime};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// The label of blocking jobs that no service's task started.
pub const OTHER: &str = "other";

/// A poll longer than this held every service on the thread, and is logged.
const LONG_POLL: Duration = Duration::from_millis(50);
/// How seldom one service's long polls are logged at most.
const LONG_POLL_EVERY: Duration = Duration::from_secs(60);

tokio::task_local! {
    static CURRENT: Arc<Counters>;
}

thread_local! {
    /// The thread's CPU time at the start of a service's poll, which the first handler polled in
    /// it starts its timing from: the clock is a syscall, not a vDSO read.
    static CPU_MARK: Cell<Option<Duration>> = const { Cell::new(None) };
}

/// The running services' counters, in the order they started.
static RUNNING: Mutex<Vec<Arc<Counters>>> = Mutex::new(Vec::new());
/// CPU time of the services runtime's blocking threads that have ended, in nanoseconds.
static ENDED_BLOCKING_NS: AtomicU64 = AtomicU64::new(0);
/// The counters of the labels of [`spawn_blocking_as`] and of [`OTHER`].
static LABELS: Mutex<BTreeMap<&'static str, Arc<Counters>>> = Mutex::new(BTreeMap::new());

#[derive(Debug, Default)]
pub(crate) struct Counters {
    name: &'static str,
    polls: AtomicU64,
    poll_ns: AtomicU64,
    poll_max_ns: AtomicU64,
    jobs: AtomicU64,
    job_wall_ns: AtomicU64,
    job_wall_max_ns: AtomicU64,
    job_cpu_ns: AtomicU64,
    job_cpu_max_ns: AtomicU64,
    in_flight: Out,
    idle: Notify,
    /// When a long poll was last logged; touched only by long polls.
    long_poll_logged: Mutex<Option<Instant>>,
    /// The handlers and work items, by name, in the order they first ran.
    parts: Mutex<Vec<Part>>,
    /// The work items that run now, set when they change.
    work: Mutex<Vec<WorkState>>,
    /// The tasks that run or wait now, set when they change.
    tasks: Mutex<Vec<WorkState>>,
    /// The kinds of events the service counts itself, by name.
    events: Mutex<Vec<(&'static str, Arc<AtomicU64>)>>,
}

impl Counters {
    fn event_counter(&self, name: &'static str) -> EventCounter {
        let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, count)) = events.iter().find(|(known, _)| *known == name) {
            return EventCounter(Arc::clone(count));
        }
        let count = Arc::new(AtomicU64::new(0));
        events.push((name, Arc::clone(&count)));
        EventCounter(count)
    }

    /// Whether a blocking job the service started after the start `mark` hasn't finished.
    pub(crate) fn jobs_out(&self, mark: u64) -> bool {
        self.in_flight.after(mark)
    }
}

/// Counts one kind of event of a service under a name, as a row of [`ServiceMetrics::parts`].
#[derive(Debug, Clone, Default)]
pub struct EventCounter(Arc<AtomicU64>);

impl EventCounter {
    /// Counts one event.
    pub fn count(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// The counter of the events called `name` of the service whose task is running: the same one for
/// every call with one name. Outside a service's task the counter counts for nobody.
#[must_use]
pub fn event_counter(name: &'static str) -> EventCounter {
    CURRENT
        .try_with(|counters| counters.event_counter(name))
        .unwrap_or_default()
}

/// Counts the starts of calls and blocking jobs, which [`Out`] orders.
static STARTS: AtomicU64 = AtomicU64::new(0);

/// The number of the latest start: a later start has a greater one.
pub(crate) fn starts() -> u64 {
    STARTS.load(Ordering::SeqCst)
}

/// What is out, by the number of its start: the calls or blocking jobs that haven't finished.
#[derive(Debug, Default)]
pub(crate) struct Out(Mutex<BTreeSet<u64>>);

impl Out {
    fn set(&self) -> std::sync::MutexGuard<'_, BTreeSet<u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the next start's number and counts it as out.
    pub(crate) fn start(&self) -> u64 {
        let start = STARTS.fetch_add(1, Ordering::SeqCst) + 1;
        self.set().insert(start);
        start
    }

    /// Ends the start `start`; whether nothing is out now.
    pub(crate) fn end(&self, start: u64) -> bool {
        let mut set = self.set();
        set.remove(&start);
        set.is_empty()
    }

    /// Whether anything that started after `mark` is out.
    pub(crate) fn after(&self, mark: u64) -> bool {
        self.set().last().is_some_and(|latest| *latest > mark)
    }

    fn is_empty(&self) -> bool {
        self.set().is_empty()
    }
}

/// What one handler or work item of a service cost.
#[derive(Debug, Clone, Default)]
struct Part {
    name: &'static str,
    runs: u64,
    wall_ns: u64,
    wall_max_ns: u64,
    cpu_ns: u64,
    cpu_max_ns: u64,
}

impl Counters {
    /// Records the work items that run now.
    pub(crate) fn set_work(&self, work: Vec<WorkState>) {
        *self.work.lock().unwrap_or_else(PoisonError::into_inner) = work;
    }

    /// Records the tasks that run or wait now.
    pub(crate) fn set_tasks(&self, tasks: Vec<WorkState>) {
        *self.tasks.lock().unwrap_or_else(PoisonError::into_inner) = tasks;
    }

    /// Whether a poll that took `took`, ending at `now`, is logged: it's long, and none was
    /// logged in the last [`LONG_POLL_EVERY`].
    fn log_long_poll(&self, took: Duration, now: Instant) -> bool {
        if took <= LONG_POLL {
            return false;
        }
        let mut last = self
            .long_poll_logged
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|last| now.saturating_duration_since(last) < LONG_POLL_EVERY) {
            return false;
        }
        *last = Some(now);
        true
    }

    /// Adds a run of the handler or item `name`.
    fn record(&self, name: &'static str, wall: Duration, cpu: Duration) {
        let (wall, cpu) = (nanos(wall), nanos(cpu));
        let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        let part = if let Some(index) = parts.iter().position(|part| part.name == name) {
            parts.get_mut(index)
        } else {
            parts.push(Part {
                name,
                ..Part::default()
            });
            parts.last_mut()
        };
        if let Some(part) = part {
            part.runs = part.runs.saturating_add(1);
            part.wall_ns = part.wall_ns.saturating_add(wall);
            part.wall_max_ns = part.wall_max_ns.max(wall);
            part.cpu_ns = part.cpu_ns.saturating_add(cpu);
            part.cpu_max_ns = part.cpu_max_ns.max(cpu);
        }
    }
}

/// A running service's counters, listed by [`service_metrics`] until this is dropped.
#[derive(Debug)]
pub(crate) struct Registered(Arc<Counters>);

impl Registered {
    /// New counters for a service called `name`, listed from now on.
    pub(crate) fn new(name: &'static str) -> Self {
        let counters = Arc::new(Counters {
            name,
            ..Counters::default()
        });
        RUNNING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(&counters));
        Self(counters)
    }

    pub(crate) fn counters(&self) -> &Arc<Counters> {
        &self.0
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|counters| !Arc::ptr_eq(counters, &self.0));
    }
}

/// A blocking job that was handed out and hasn't finished or been dropped.
struct InFlight(Arc<Counters>, u64);

impl InFlight {
    fn new(counters: &Arc<Counters>) -> Self {
        let start = counters.in_flight.start();
        Self(Arc::clone(counters), start)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.0.in_flight.end(self.1) {
            self.0.idle.notify_waiters();
        }
    }
}

/// What one service cost while it ran, as [`service_metrics`] reads it.
///
/// Times are in microseconds. The shell's clients take the difference of two reads for a rate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceMetrics {
    /// The service's name, or the label of [`spawn_blocking_as`].
    pub name: String,
    /// Polls of the service's task: one per wakeup that ran any of its code.
    pub polls: u64,
    /// Wall time inside those polls, which on the services thread is its CPU time unless the
    /// thread was preempted.
    pub poll_us: u64,
    /// The longest single poll.
    pub poll_max_us: u64,
    /// Blocking jobs finished.
    pub jobs: u64,
    /// Wall time of those jobs, total.
    pub job_wall_us: u64,
    /// The longest job's wall time.
    pub job_wall_max_us: u64,
    /// CPU time of those jobs, kernel time included, total: the thread's CPU clock around each.
    pub job_cpu_us: u64,
    /// The most CPU time one job took.
    pub job_cpu_max_us: u64,
    /// Its handlers and work items, in the order they first ran.
    pub parts: Vec<PartMetrics>,
    /// Its work items that run now, in the order the work declares them, then its tasks.
    pub work: Vec<WorkState>,
}

/// One work item of a running service as it is now: a row of [`ServiceMetrics::work`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkState {
    /// The item as [`Work::described`](crate::actor::Work::described) writes it.
    pub item: String,
    /// `running`, `starting` (waiting for its start), or `backing off` after a failure.
    pub state: String,
}

/// What one handler or work item of a service cost: a row of [`ServiceMetrics::parts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartMetrics {
    /// The handler's or item's static name: an action's type, a work item's name.
    pub name: String,
    /// How often it ran to its end.
    pub runs: u64,
    /// Wall time from its start to its end, waits included, total.
    pub wall_us: u64,
    /// The longest run's wall time.
    pub wall_max_us: u64,
    /// CPU time of the thread while it was polled, total.
    pub cpu_us: u64,
    /// The most CPU time one run took.
    pub cpu_max_us: u64,
}

/// The counters of every running service, in the order they started. Any thread.
///
/// Two instances of one name are added up. Those of the labels of [`spawn_blocking_as`] and of
/// [`OTHER`] follow, by label.
#[must_use]
pub fn service_metrics() -> Vec<ServiceMetrics> {
    let mut rows: Vec<ServiceMetrics> = Vec::new();
    let running = RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let labels: Vec<Arc<Counters>> = LABELS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .cloned()
        .collect();
    for counters in running.iter().chain(&labels) {
        let row = if let Some(index) = rows.iter().position(|row| row.name == counters.name) {
            rows.get_mut(index)
        } else {
            rows.push(ServiceMetrics {
                name: counters.name.to_owned(),
                ..ServiceMetrics::default()
            });
            rows.last_mut()
        };
        if let Some(row) = row {
            add(row, counters);
        }
    }
    rows
}

fn add(row: &mut ServiceMetrics, counters: &Counters) {
    let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
    let micros = |counter: &AtomicU64| load(counter) / 1000;
    row.polls = row.polls.saturating_add(load(&counters.polls));
    row.poll_us = row.poll_us.saturating_add(micros(&counters.poll_ns));
    row.poll_max_us = row.poll_max_us.max(micros(&counters.poll_max_ns));
    row.jobs = row.jobs.saturating_add(load(&counters.jobs));
    row.job_wall_us = row
        .job_wall_us
        .saturating_add(micros(&counters.job_wall_ns));
    row.job_wall_max_us = row.job_wall_max_us.max(micros(&counters.job_wall_max_ns));
    row.job_cpu_us = row.job_cpu_us.saturating_add(micros(&counters.job_cpu_ns));
    row.job_cpu_max_us = row.job_cpu_max_us.max(micros(&counters.job_cpu_max_ns));
    let parts = counters
        .parts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    row.work.extend(
        counters
            .work
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned(),
    );
    row.work.extend(
        counters
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned(),
    );
    let events: Vec<(&'static str, u64)> = counters
        .events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(name, count)| (*name, load(count)))
        .filter(|(_, runs)| *runs > 0)
        .collect();
    let counted = events.into_iter().map(|(name, runs)| Part {
        name,
        runs,
        ..Part::default()
    });
    for part in parts.into_iter().chain(counted) {
        let into = if let Some(index) = row.parts.iter().position(|row| row.name == part.name) {
            row.parts.get_mut(index)
        } else {
            row.parts.push(PartMetrics {
                name: part.name.to_owned(),
                ..PartMetrics::default()
            });
            row.parts.last_mut()
        };
        if let Some(into) = into {
            into.runs = into.runs.saturating_add(part.runs);
            into.wall_us = into.wall_us.saturating_add(part.wall_ns / 1000);
            into.wall_max_us = into.wall_max_us.max(part.wall_max_ns / 1000);
            into.cpu_us = into.cpu_us.saturating_add(part.cpu_ns / 1000);
            into.cpu_max_us = into.cpu_max_us.max(part.cpu_max_ns / 1000);
        }
    }
}

fn label(name: &'static str) -> Arc<Counters> {
    let mut labels = LABELS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(labels.entry(name).or_insert_with(|| {
        Arc::new(Counters {
            name,
            ..Counters::default()
        })
    }))
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Runs `future` as the task of the service whose `counters` these are: counts its polls, and
/// makes [`spawn_blocking`] inside it count for the service. A poll over [`LONG_POLL`] is logged
/// as a warning with its CPU time: about its wall time when the service computed, far less when
/// it waited (a blocking call, page faults).
pub(crate) fn metered<F: Future>(
    counters: Arc<Counters>,
    future: F,
) -> impl Future<Output = F::Output> + use<F> {
    let polled = Arc::clone(&counters);
    CURRENT.scope(counters, async move {
        let mut future = pin!(future);
        poll_fn(|cx| {
            let start = Instant::now();
            let cpu_start = thread_cpu();
            let outer = CPU_MARK.replace(Some(cpu_start));
            let ready = future.as_mut().poll(cx);
            CPU_MARK.set(outer);
            let elapsed = start.elapsed();
            let took = nanos(elapsed);
            polled.polls.fetch_add(1, Ordering::Relaxed);
            polled.poll_ns.fetch_add(took, Ordering::Relaxed);
            polled.poll_max_ns.fetch_max(took, Ordering::Relaxed);
            if polled.log_long_poll(elapsed, Instant::now()) {
                tracing::warn!(
                    service = polled.name,
                    poll_ms = elapsed.as_millis(),
                    cpu_ms = thread_cpu().saturating_sub(cpu_start).as_millis(),
                    "a poll held the services thread"
                );
            }
            ready
        })
        .await
    })
}

/// Runs the handler or work item `name` of the service whose `counters` these are, and counts
/// the run once it ends: its wall time from the first poll to the end, and the thread's CPU time
/// inside its polls. A run cut short by a stop isn't counted.
pub(crate) async fn timed<F: Future>(
    counters: &Counters,
    name: &'static str,
    future: F,
) -> F::Output {
    let started = Instant::now();
    let mut cpu = Duration::ZERO;
    let mut future = pin!(future);
    let output = poll_fn(|cx| {
        // a later handler in the same poll reads its own start, so the runtime's work between
        // the two doesn't count for it
        let before = CPU_MARK.take().unwrap_or_else(thread_cpu);
        let polled = future.as_mut().poll(cx);
        cpu = cpu.saturating_add(thread_cpu().saturating_sub(before));
        polled
    })
    .await;
    counters.record(name, started.elapsed(), cpu);
    output
}

/// Waits until every blocking job that the service whose `counters` these are started has
/// finished, so that nothing of it runs after it is reported stopped. The caller bounds the wait.
pub(crate) async fn jobs_done(counters: &Counters) {
    loop {
        let mut idle = pin!(counters.idle.notified());
        idle.as_mut().enable();
        if counters.in_flight.is_empty() {
            return;
        }
        idle.await;
    }
}

/// Adds the CPU time of the calling thread, a blocking thread of the services runtime that ends,
/// to [`ended_blocking_cpu`].
pub(crate) fn blocking_thread_ended() {
    ENDED_BLOCKING_NS.fetch_add(nanos(thread_cpu()), Ordering::Relaxed);
}

/// The CPU time the services runtime's blocking threads used that have ended since the process
/// started: the pool ends a thread that idles, and the live threads' own clocks leave it out.
#[must_use]
pub fn ended_blocking_cpu() -> Duration {
    Duration::from_nanos(ENDED_BLOCKING_NS.load(Ordering::Relaxed))
}

/// The CPU time of the calling thread, user and kernel.
fn thread_cpu() -> Duration {
    let time = clock_gettime(ClockId::ThreadCPUTime);
    Duration::new(
        u64::try_from(time.tv_sec).unwrap_or(0),
        u32::try_from(time.tv_nsec).unwrap_or(0),
    )
}

fn timed_job<F, R>(counters: Arc<Counters>, job: F) -> impl FnOnce() -> R + Send + 'static
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let in_flight = InFlight::new(&counters);
    move || {
        let _in_flight = in_flight;
        let wall = Instant::now();
        let cpu = thread_cpu();
        let result = job();
        let wall = nanos(wall.elapsed());
        let cpu = nanos(thread_cpu().saturating_sub(cpu));
        counters.jobs.fetch_add(1, Ordering::Relaxed);
        counters.job_wall_ns.fetch_add(wall, Ordering::Relaxed);
        counters.job_wall_max_ns.fetch_max(wall, Ordering::Relaxed);
        counters.job_cpu_ns.fetch_add(cpu, Ordering::Relaxed);
        counters.job_cpu_max_ns.fetch_max(cpu, Ordering::Relaxed);
        result
    }
}

fn current() -> Arc<Counters> {
    CURRENT
        .try_with(Arc::clone)
        .unwrap_or_else(|_outside| label(OTHER))
}

/// Wraps `job` so that running it counts (number, wall time, CPU time) for the service whose task
/// calls this.
///
/// For spawners that don't take part in [`spawn_blocking`], such as
/// [`JoinSet::spawn_blocking`](tokio::task::JoinSet::spawn_blocking).
///
/// Counts under [`OTHER`] outside a service's own task; a job that panics isn't counted. The job
/// counts as in flight from this call until it has run or is dropped: the runtime waits for it
/// when the service stops.
pub fn counted<F, R>(job: F) -> impl FnOnce() -> R + Send + 'static
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    timed_job(current(), job)
}

/// [`tokio::task::spawn_blocking`] that counts the job (number, wall time, CPU time) for the
/// service whose task calls it. Services use it for every blocking read or write.
///
/// Outside a service's own task, the job counts under [`OTHER`]; use [`spawn_blocking_as`]
/// there. A job that panics isn't counted.
///
/// # Panics
///
/// Like tokio's: outside a tokio runtime.
pub fn spawn_blocking<F, R>(job: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    #[expect(
        clippy::disallowed_methods,
        reason = "this is the helper that counts the job"
    )]
    tokio::task::spawn_blocking(counted(job))
}

/// Like [`spawn_blocking`], for work that no service's task starts, on `runtime` and counted
/// under `label` (`"icons"`).
pub fn spawn_blocking_as<F, R>(runtime: &Handle, label: &'static str, job: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    #[expect(
        clippy::disallowed_methods,
        reason = "this is the helper that counts the job"
    )]
    runtime.spawn_blocking(timed_job(self::label(label), job))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> ServiceMetrics {
        service_metrics()
            .into_iter()
            .find(|metrics| metrics.name == name)
            .unwrap_or_default()
    }

    #[test]
    fn a_long_poll_is_logged_once_a_minute_at_most() {
        let counters = Counters::default();
        let start = Instant::now();
        let long = LONG_POLL + Duration::from_millis(1);
        assert!(!counters.log_long_poll(LONG_POLL, start), "at the limit");
        assert!(counters.log_long_poll(long, start));
        assert!(!counters.log_long_poll(long, start + Duration::from_secs(59)));
        assert!(counters.log_long_poll(long, start + LONG_POLL_EVERY));
    }

    #[tokio::test]
    async fn polls_are_counted_for_the_service_and_its_row_goes_with_it() {
        let registered = Registered::new("metrics-polls");
        metered(Arc::clone(registered.counters()), async {
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        })
        .await;
        let metrics = named("metrics-polls");
        assert_eq!(metrics.polls, 3);
        assert!(metrics.poll_max_us <= metrics.poll_us);
        drop(registered);
        assert_eq!(named("metrics-polls"), ServiceMetrics::default());
    }

    #[tokio::test]
    async fn a_blocking_job_counts_for_the_service_that_started_it() {
        let registered = Registered::new("metrics-job");
        metered(Arc::clone(registered.counters()), async {
            spawn_blocking(|| {
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(20) {
                    std::hint::spin_loop();
                }
            })
            .await
            .unwrap();
        })
        .await;
        let metrics = named("metrics-job");
        assert_eq!(metrics.jobs, 1);
        assert!(metrics.job_wall_us >= 20_000, "{metrics:?}");
        // a sleeping job has none; a busy machine takes the spinner off the core for most of its 20 ms
        assert!(
            metrics.job_cpu_us >= 2_000,
            "a spin is CPU time: {metrics:?}"
        );
        assert_eq!(metrics.job_wall_max_us, metrics.job_wall_us);
    }

    #[tokio::test]
    async fn waiting_costs_wall_time_and_no_cpu() {
        spawn_blocking_as(&Handle::current(), "metrics-wait", || {
            std::thread::park_timeout(Duration::from_millis(30));
        })
        .await
        .unwrap();
        let metrics = named("metrics-wait");
        assert!(metrics.job_wall_us >= 30_000, "{metrics:?}");
        assert!(metrics.job_cpu_us < 10_000, "{metrics:?}");
    }

    #[tokio::test]
    async fn a_job_outside_a_service_counts_as_other() {
        spawn_blocking(|| ()).await.unwrap();
        assert!(named(OTHER).jobs >= 1);
    }

    #[tokio::test]
    async fn events_are_parts_by_name_with_runs_and_no_time() {
        let registered = Registered::new("metrics-events");
        metered(Arc::clone(registered.counters()), async {
            let (a, again) = (event_counter("a"), event_counter("a"));
            a.count();
            again.count();
            event_counter("b").count();
            // never counted: no row
            drop(event_counter("c"));
        })
        .await;
        let metrics = named("metrics-events");
        let rows: Vec<(&str, u64, u64)> = metrics
            .parts
            .iter()
            .map(|part| (part.name.as_str(), part.runs, part.wall_us))
            .collect();
        assert_eq!(rows, [("a", 2, 0), ("b", 1, 0)]);
        event_counter("outside").count();
    }

    #[tokio::test]
    async fn parts_are_rows_by_name_with_wall_and_cpu_time_apart() {
        let registered = Registered::new("metrics-parts");
        let counters = registered.counters();
        for _ in 0..3 {
            timed(counters, "tick", async {
                tokio::time::sleep(Duration::from_millis(40)).await;
            })
            .await;
        }
        timed(counters, "Rescan", async {}).await;
        let metrics = named("metrics-parts");
        let names: Vec<&str> = metrics
            .parts
            .iter()
            .map(|part| part.name.as_str())
            .collect();
        assert_eq!(names, ["tick", "Rescan"]);
        let tick = metrics.parts.first().unwrap();
        assert_eq!(tick.runs, 3);
        assert!(tick.wall_us >= 120_000, "{tick:?}");
        assert!(
            tick.cpu_us < tick.wall_us / 2,
            "a wait is no CPU time: {tick:?}"
        );
        drop(registered);
        assert!(
            named("metrics-parts").parts.is_empty(),
            "pruned with its service"
        );
    }

    #[tokio::test]
    async fn two_instances_of_a_name_add_up_in_one_row() {
        let (first, second) = (
            Registered::new("metrics-twice"),
            Registered::new("metrics-twice"),
        );
        timed(first.counters(), "tick", async {}).await;
        timed(second.counters(), "tick", async {}).await;
        let rows: Vec<ServiceMetrics> = service_metrics()
            .into_iter()
            .filter(|row| row.name == "metrics-twice")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.first().unwrap().parts.first().unwrap().runs, 2);
        drop(first);
        assert_eq!(named("metrics-twice").parts.first().unwrap().runs, 1);
    }
}
