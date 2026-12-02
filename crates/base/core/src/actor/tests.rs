//! The actor runtime against probe actors: handlers as plain methods, `work_for` as a table,
//! poll-shaped sources, per-item backoff, params at 60 Hz, held work at every end, slow calls,
//! panics, the fixed point, fair polling, the mailbox's rules, supervision and metrics.
#![expect(
    clippy::unused_async_trait_impl,
    reason = "the starts here stand for ones that connect to a backend"
)]
#![expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "the runtime sets a handler's shape: it passes params and keys by reference, and a \
              probe's handler may not need the actor"
)]

use std::assert_matches;
use std::cell::Cell;
use std::future::pending;
use std::pin::pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use tokio::io::AsyncWriteExt as _;
use tokio::process::ChildStdin;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::{JoinError, JoinSet, LocalSet};
use tokio::time::{Instant, sleep, timeout};

use super::mailbox::Queue;
use super::*;
use crate::runtime::{Attempts, BoxedAction, BoxedEvent, Events, Local, Mailbox, ServicesThread};
use crate::{Availability, Process, Recover, Recovery, UnavailableReason};

const PERIOD: Duration = Duration::from_millis(200);
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
enum ProbeError {
    #[error("a flaky read")]
    Flaky,
    #[error("the backend broke")]
    Broken,
}

impl Recover for ProbeError {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Flaky => Recovery::Backoff,
            Self::Broken => Recovery::Retry,
        }
    }
}

/// What the probe has seen, published after every handler.
#[derive(Debug, Clone, PartialEq, Default)]
struct Seen {
    actions: u32,
    items: Vec<u32>,
    ticks_a: u32,
    ticks_b: u32,
    /// The params each of `a`'s ticks saw.
    params: Vec<u32>,
    gammas: Vec<u32>,
    slow: Vec<u32>,
    rung: u32,
    /// Whether the lease was held when `Check` came.
    checks: Vec<bool>,
    joined: Vec<u32>,
    taps: u32,
    secrets: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a probe's wishes are flags, as a view's are"
)]
struct Wants {
    b: bool,
    held: bool,
    bell: bool,
    slow_lease: bool,
    fail_lease: bool,
    stuck: bool,
}

/// What outlives the probe's runs: the test's ends of its sources, and a log of its held work.
#[derive(Clone)]
struct Config {
    items: Arc<Mutex<mpsc::Receiver<u32>>>,
    bell: Arc<Notify>,
    log: Arc<Mutex<Vec<&'static str>>>,
}

struct Probe {
    seen: Seen,
    items: Arc<Mutex<mpsc::Receiver<u32>>>,
    gamma: u32,
    fail_b: bool,
    bell: Arc<Notify>,
    log: Arc<Mutex<Vec<&'static str>>>,
    lease: bool,
    joins: JoinSet<u32>,
}

struct Bump;
struct SetGamma(u32);
struct Slow(u32);
/// A call that never ends, as one that lasts as long as a connection.
struct Forever;
struct FailB(bool);
struct Panic;
struct CallThatPanics;
struct JobThatPanics;
struct Check;
struct Join(u32);
struct Tap;
/// A task that calls out for 20 s, then reports.
struct TaskCall(u32);
/// A task that waits for an `until` that never holds.
struct TaskParked;
/// A blocking job that waits for the test to send on its gate, started outside the ctx's calls.
struct HeldJob(Arc<Mutex<std::sync::mpsc::Receiver<()>>>);
struct Secret(&'static str);
struct Fail(ProbeError);

impl ActionType for Bump {
    const WAITS: bool = true;
}
impl ActionType for SetGamma {
    const KIND: ActionKind = ActionKind::Setter;
    fn replaces(&self, _waiting: &Self) -> bool {
        true
    }
}
impl ActionType for Slow {
    const WAITS: bool = true;
}
impl ActionType for Forever {
    const WAITS: bool = true;
}
impl ActionType for FailB {
    const WAITS: bool = true;
}
impl ActionType for Panic {
    const WAITS: bool = true;
}
impl ActionType for CallThatPanics {
    const WAITS: bool = true;
}
impl ActionType for JobThatPanics {
    const WAITS: bool = true;
}
impl ActionType for Check {
    const WAITS: bool = true;
}
impl ActionType for Join {
    const WAITS: bool = true;
}
impl ActionType for Tap {
    const WAITS: bool = true;
}
impl ActionType for TaskCall {
    const WAITS: bool = true;
}
impl ActionType for TaskParked {
    const WAITS: bool = true;
}
impl ActionType for HeldJob {
    const WAITS: bool = true;
}
impl ActionType for Secret {
    // a `no_wait` command: it carries a secret, so it never waits for a service
    const WAITS: bool = false;
}
impl ActionType for Fail {
    const WAITS: bool = true;
}

impl Probe {
    fn new(config: &Config) -> Self {
        Self {
            seen: Seen::default(),
            items: Arc::clone(&config.items),
            gamma: 0,
            fail_b: false,
            bell: Arc::clone(&config.bell),
            log: Arc::clone(&config.log),
            lease: false,
            joins: JoinSet::new(),
        }
    }

    fn publish(&self, ctx: &mut Ctx<Self>) {
        ctx.publish(self.seen.clone());
    }

    fn log(&self, entry: &'static str) {
        self.log.lock().unwrap().push(entry);
    }

    async fn bump(&mut self, _: Bump, ctx: &mut Ctx<Self>) {
        // an async handler, beside the plain ones
        tokio::task::yield_now().await;
        self.seen.actions += 1;
        self.publish(ctx);
    }

    fn held_job(&mut self, HeldJob(gate): HeldJob, _ctx: &mut Ctx<Self>) {
        // a job a client library started, which the ctx doesn't know; the pool runs it on its own
        drop(crate::spawn_blocking(move || {
            gate.lock().unwrap().recv().unwrap_or_default();
        }));
    }

    fn task_call(&mut self, TaskCall(value): TaskCall, ctx: &mut Ctx<Self>) {
        ctx.task(async move |actor: ActorRef<Self>| {
            sleep(Duration::from_secs(20)).await;
            actor
                .with(move |probe: &mut Self, ctx| {
                    probe.seen.slow.push(value);
                    probe.publish(ctx);
                    Ok(())
                })
                .await;
        });
    }

    fn task_parked(&mut self, _: TaskParked, ctx: &mut Ctx<Self>) {
        ctx.task(async |actor: ActorRef<Self>| {
            actor.until(|_: &Self| None::<()>).await;
        });
    }

    fn tap(&mut self, _: Tap, ctx: &mut Ctx<Self>) {
        self.seen.taps += 1;
        self.publish(ctx);
    }

    fn set_gamma(&mut self, SetGamma(gamma): SetGamma, ctx: &mut Ctx<Self>) {
        self.gamma = gamma;
        self.seen.gammas.push(gamma);
        self.publish(ctx);
    }

    fn fail_b(&mut self, FailB(fail): FailB, _ctx: &mut Ctx<Self>) {
        self.fail_b = fail;
    }

    fn panic(&mut self, _: Panic, _ctx: &mut Ctx<Self>) {
        panic!("a handler that panics");
    }

    fn call_that_panics(&mut self, _: CallThatPanics, ctx: &mut Ctx<Self>) {
        ctx.spawn(async { panic!("a call that panics") }, Self::slow_done);
    }

    fn job_that_panics(&mut self, _: JobThatPanics, ctx: &mut Ctx<Self>) {
        ctx.spawn_blocking(|| -> u32 { panic!("a job that panics") }, Self::slow_done);
    }

    fn fail(&mut self, Fail(error): Fail, _ctx: &mut Ctx<Self>) -> Result<(), ProbeError> {
        Err(error)
    }

    fn check(&mut self, _: Check, ctx: &mut Ctx<Self>) {
        self.seen.checks.push(self.lease);
        self.publish(ctx);
    }

    fn secret(&mut self, Secret(text): Secret, ctx: &mut Ctx<Self>) {
        self.seen.secrets.push(text);
        self.publish(ctx);
    }

    fn join(&mut self, Join(value): Join, _ctx: &mut Ctx<Self>) {
        self.joins.spawn(async move { value });
    }

    fn joined(
        &mut self,
        joined: Result<u32, JoinError>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ProbeError> {
        self.seen
            .joined
            .push(joined.map_err(|_join_error| ProbeError::Broken)?);
        self.publish(ctx);
        Ok(())
    }

    fn slow(&mut self, Slow(value): Slow, ctx: &mut Ctx<Self>) {
        ctx.spawn(
            async move {
                sleep(Duration::from_secs(20)).await;
                value
            },
            Self::slow_done,
        );
    }

    fn forever(&mut self, _: Forever, ctx: &mut Ctx<Self>) {
        ctx.spawn(pending::<u32>(), Self::slow_done);
    }

    fn slow_done(&mut self, value: u32, ctx: &mut Ctx<Self>) {
        self.seen.slow.push(value);
        self.publish(ctx);
    }

    fn poll_items(&mut self, cx: &mut Context<'_>) -> Poll<Option<u32>> {
        self.items.lock().unwrap().poll_recv(cx)
    }

    #[expect(
        clippy::panic_in_result_fn,
        reason = "13 is the item whose handler panics"
    )]
    fn item(&mut self, item: Option<u32>, ctx: &mut Ctx<Self>) -> Result<(), ProbeError> {
        match item {
            Some(0) => Err(ProbeError::Broken),
            Some(13) => panic!("a source whose handler panics"),
            Some(item) => {
                self.seen.items.push(item);
                self.publish(ctx);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn tick_a(&mut self, gamma: &u32, ctx: &mut Ctx<Self>) {
        self.seen.ticks_a += 1;
        self.seen.params.push(*gamma);
        self.publish(ctx);
    }

    fn tick_b(&mut self, ctx: &mut Ctx<Self>) -> Result<(), ProbeError> {
        if self.fail_b {
            return Err(ProbeError::Flaky);
        }
        self.seen.ticks_b += 1;
        self.publish(ctx);
        Ok(())
    }

    fn take(&mut self, _ctx: &mut Ctx<Self>) {
        self.lease = true;
        self.log("take");
    }

    fn release(&mut self, _ctx: &mut Ctx<Self>) {
        self.lease = false;
        self.log("release");
    }

    async fn take_slowly(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("take slowly");
        pending::<()>().await;
    }

    fn release_slowly(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("release slowly");
    }

    fn take_and_fail(&mut self, _ctx: &mut Ctx<Self>) -> Result<(), ProbeError> {
        self.log("take and fail");
        Err(ProbeError::Flaky)
    }

    fn release_failed(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("release failed");
    }

    fn take_stuck(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("take stuck");
    }

    async fn release_never(&mut self, _ctx: &mut Ctx<Self>) {
        pending::<()>().await;
    }

    /// A source that makes a future at every poll: unsupported, as the test of it shows.
    fn poll_bell(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        pin!(self.bell.notified()).poll(cx)
    }

    fn rung(&mut self, (): (), ctx: &mut Ctx<Self>) {
        self.seen.rung += 1;
        self.publish(ctx);
    }

    fn answer(&mut self, ask: &String, ctx: &mut Ctx<Self>) {
        ctx.answer_any(ask, u32::try_from(ask.len()).unwrap_or_default());
    }
}

impl Actor for Probe {
    const NAME: &'static str = "probe";
    type Config = Config;
    type State = Seen;
    type Wants = Wants;
    type Query = String;
    type Answer = u32;
    type Error = ProbeError;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers
            .action(Self::bump)
            .action(Self::set_gamma)
            .action(Self::slow)
            .action(Self::task_call)
            .action(Self::task_parked)
            .action(Self::forever)
            .action(Self::fail_b)
            .action(Self::panic)
            .action(Self::call_that_panics)
            .action(Self::job_that_panics)
            .action(Self::fail)
            .action(Self::check)
            .action(Self::secret)
            .action(Self::join)
            .action(Self::tap)
            .action(Self::held_job);
    }

    async fn start(config: &Config, _ctx: &mut Ctx<Self>) -> Result<Self, ProbeError> {
        Ok(Self::new(config))
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.poll("items", Self::poll_items, Self::item);
        work.events("joined", |probe| &mut probe.joins, Self::joined);
        if !demand.wants.bell {
            // no timer beside the bell: nothing else wakes the actor
            work.every_with("a", PERIOD, self.gamma, Self::tick_a);
        }
        if demand.wants.b {
            work.every("b", PERIOD, Self::tick_b);
        }
        if demand.wants.held {
            work.hold("lease", Self::take, Self::release);
        }
        if demand.wants.slow_lease {
            work.hold("slow-lease", Self::take_slowly, Self::release_slowly);
        }
        if demand.wants.fail_lease {
            work.hold("fail-lease", Self::take_and_fail, Self::release_failed);
        }
        if demand.wants.stuck {
            work.hold("stuck", Self::take_stuck, Self::release_never);
        }
        if demand.wants.bell {
            work.poll("bell", Self::poll_bell, Self::rung);
        }
        for ask in &demand.queries {
            work.every_for("answer", ask.clone(), PERIOD, Self::answer);
        }
        work
    }
}

/// A demand of wishes alone.
fn wished<W, A>(wants: W) -> Demand<W, A> {
    Demand {
        wants,
        queries: Vec::new(),
    }
}

async fn local<F: Future>(test: F) -> F::Output {
    LocalSet::new().run_until(test).await
}

fn config() -> (Config, mpsc::Sender<u32>) {
    let (items, received) = mpsc::channel(16);
    let config = Config {
        items: Arc::new(Mutex::new(received)),
        bell: Arc::new(Notify::new()),
        log: Arc::default(),
    };
    (config, items)
}

struct Probed {
    running: Local<Probe>,
    items: mpsc::Sender<u32>,
    bell: Arc<Notify>,
    log: Arc<Mutex<Vec<&'static str>>>,
}

fn probe() -> Probed {
    let (config, items) = config();
    let (bell, log) = (Arc::clone(&config.bell), Arc::clone(&config.log));
    Probed {
        running: Local::<Probe>::start(config),
        items,
        bell,
        log,
    }
}

impl Probed {
    fn mailbox(&self) -> &Mailbox<Probe> {
        &self.running.spawned.mailbox
    }

    fn wants(&self, wants: Wants) {
        self.mailbox().demand(wished(wants));
    }

    async fn until(&mut self, done: impl Fn(&Seen) -> bool) -> Seen {
        let snapshot = &mut self.running.spawned.snapshot;
        timeout(PATIENCE, async {
            loop {
                let seen = snapshot.borrow_and_update().value.as_ref().clone();
                if done(&seen) {
                    return seen;
                }
                snapshot.changed().await.expect("the actor is gone");
            }
        })
        .await
        .expect("never came")
    }

    fn seen(&self) -> Seen {
        self.running
            .spawned
            .snapshot
            .borrow()
            .value
            .as_ref()
            .clone()
    }

    async fn until_available(&mut self, done: impl Fn(&Availability) -> bool) -> Availability {
        until_available(&mut self.running.spawned.availability, done).await
    }

    async fn logged(&self, entry: &'static str, times: usize) {
        let count = || {
            self.log
                .lock()
                .unwrap()
                .iter()
                .filter(|logged| **logged == entry)
                .count()
        };
        timeout(PATIENCE, async {
            while count() < times {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{entry} wasn't logged {times} times: {:?}", self.log()));
    }

    fn log(&self) -> Vec<&'static str> {
        self.log.lock().unwrap().clone()
    }
}

async fn until_available(
    availability: &mut watch::Receiver<Availability>,
    done: impl Fn(&Availability) -> bool,
) -> Availability {
    timeout(PATIENCE, async {
        loop {
            let now = availability.borrow_and_update().clone();
            if done(&now) {
                return now;
            }
            availability.changed().await.expect("the actor is gone");
        }
    })
    .await
    .expect("never came")
}

fn unavailable(availability: &Availability) -> bool {
    matches!(availability, Availability::Unavailable { .. })
}

fn available(availability: &Availability) -> bool {
    *availability == Availability::Available
}

#[tokio::test(start_paused = true)]
async fn a_handler_is_a_plain_method_and_publishes_into_its_ctx() {
    let (config, _items) = config();
    let mut probe = Probe::new(&config);
    let mut ctx = Ctx::detached();
    probe.bump(Bump, &mut ctx).await;
    probe.bump(Bump, &mut ctx).await;
    probe.tap(Tap, &mut ctx);
    assert_eq!(ctx.published().actions, 2);
    assert_eq!(ctx.published().taps, 1);
    probe.answer(&"wlan0".to_owned(), &mut ctx);
    assert_eq!(ctx.answered_any(&"wlan0".to_owned()), Some(&5));
    // a call's result comes back as a handler, which `settle` runs
    probe.slow(Slow(4), &mut ctx);
    Ctx::settle(&mut probe, &mut ctx).await.unwrap();
    assert_eq!(ctx.published().slow, [4]);
}

#[tokio::test(start_paused = true)]
async fn a_result_handler_runs_once_and_may_consume_what_it_holds() {
    let (config, _items) = config();
    let mut probe = Probe::new(&config);
    let mut ctx = Ctx::detached();
    let held = String::from("held");
    ctx.spawn(
        async { 7_u32 },
        move |probe: &mut Probe, value: u32, ctx: &mut Ctx<Probe>| {
            drop(held);
            probe.seen.slow.push(value);
            probe.publish(ctx);
        },
    );
    Ctx::settle(&mut probe, &mut ctx).await.unwrap();
    assert_eq!(ctx.published().slow, [7]);
}

#[test]
fn work_for_is_a_table_of_demand_and_state() {
    let (config, _items) = config();
    let mut probe = Probe::new(&config);
    probe.gamma = 7;
    let cases = [
        (
            Wants::default(),
            vec![],
            vec!["items", "joined", "a[()](200ms, 7)"],
        ),
        (
            Wants {
                b: true,
                held: true,
                ..Wants::default()
            },
            vec!["x".to_owned()],
            vec![
                "items",
                "joined",
                "a[()](200ms, 7)",
                "b[()](200ms, ())",
                "lease[()](held, ())",
                "answer[\"x\"](200ms, \"x\")",
            ],
        ),
        (
            Wants {
                bell: true,
                ..Wants::default()
            },
            vec![],
            vec!["items", "joined", "bell"],
        ),
    ];
    for (wants, queries, expected) in cases {
        let work = probe.work_for(&Demand { wants, queries });
        assert_eq!(work.described(), expected);
    }
}

#[test]
fn an_item_declared_twice_is_the_later_declaration() {
    let mut work = Work::<Probe>::new();
    work.every_for("a", 1, PERIOD, Probe::tick_a)
        .every_for("a", 2, PERIOD, Probe::tick_a)
        .every_for("a", 1, PERIOD, Probe::tick_a);
    assert_eq!(
        work.described(),
        ["a[1](200ms, 1)", "a[2](200ms, 2)"],
        "an item is its name and key"
    );
    let mut work = Work::<Probe>::new();
    work.every_with("a", PERIOD, 1, Probe::tick_a)
        .every_with("a", PERIOD, 9, Probe::tick_a);
    assert_eq!(
        work.described(),
        ["a[()](200ms, 9)"],
        "an item is its name; the later params win"
    );
}

#[tokio::test]
async fn the_runtime_keeps_one_of_an_item_declared_twice_with_its_later_params() {
    let (config, _items) = config();
    let mut probe = Probe::new(&config);
    let mut ctx = Ctx::detached();
    let counters = crate::metrics::Counters::default();
    let mut running = running::Running::default();
    let stop = tokio_util::sync::CancellationToken::new();
    let declared = |items: &[(&'static str, u32)]| {
        let mut work = Work::<Probe>::new();
        for (name, params) in items {
            work.every_with(name, PERIOD, *params, Probe::tick_a);
        }
        work
    };
    let cases = [
        (
            vec![("a", 1), ("b", 1), ("a", 2)],
            ["a[()](200ms, 2)", "b[()](200ms, 1)"],
        ),
        // kept slots, one declared again later with other params
        (
            vec![("a", 3), ("b", 1), ("a", 4)],
            ["a[()](200ms, 4)", "b[()](200ms, 1)"],
        ),
        // moved, then declared again: the slots keep their order
        (
            vec![("b", 1), ("a", 5), ("a", 6)],
            ["a[()](200ms, 6)", "b[()](200ms, 1)"],
        ),
        (
            vec![("a", 7), ("a", 8), ("b", 2)],
            ["a[()](200ms, 8)", "b[()](200ms, 2)"],
        ),
    ];
    for (items, expected) in cases {
        let work = declared(&items);
        running
            .reconcile(work, &mut probe, &mut ctx, &counters, &stop)
            .await
            .unwrap();
        assert_eq!(running.described(), expected, "{items:?}");
    }
}

#[tokio::test]
async fn a_poll_shaped_source_borrowing_the_actor_serves_its_items() {
    local(async {
        let mut probe = probe();
        for item in [3, 4, 5] {
            probe.items.send(item).await.unwrap();
        }
        let seen = probe.until(|seen| seen.items.len() == 3).await;
        assert_eq!(seen.items, [3, 4, 5]);
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_join_set_is_a_stream_polled_again_after_a_handler_fills_it() {
    local(async {
        let mut probe = probe();
        probe.mailbox().act(Join(7));
        probe.mailbox().act(Join(8));
        let seen = probe.until(|seen| seen.joined.len() == 2).await;
        assert_eq!(seen.joined.iter().sum::<u32>(), 15);
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_sync_handler_is_registered_beside_async_ones() {
    local(async {
        let mut probe = probe();
        probe.mailbox().act(Tap);
        probe.mailbox().act(Bump);
        probe
            .until(|seen| seen.taps == 1 && seen.actions == 1)
            .await;
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_slow_call_holds_up_no_action_and_no_item_and_a_stop_ends_it_at_once() {
    local(async {
        let mut probe = probe();
        probe.mailbox().act(Slow(1));
        for _ in 0..3 {
            probe.mailbox().act(Bump);
        }
        probe.items.send(9).await.unwrap();
        let seen = probe
            .until(|seen| seen.actions == 3 && seen.items == [9])
            .await;
        assert!(seen.slow.is_empty(), "the 20 s call is still out");
        let stopping = std::time::Instant::now();
        probe.running.shutdown().await;
        assert!(
            stopping.elapsed() < Duration::from_millis(100),
            "the stop took {:?}",
            stopping.elapsed()
        );
    })
    .await;
}

#[tokio::test]
async fn params_at_60_hz_update_in_place_without_a_restart() {
    local(async {
        let mut probe = probe();
        probe.until(|seen| seen.ticks_a >= 1).await;
        let started = std::time::Instant::now();
        let mut sent = 0;
        while started.elapsed() < Duration::from_secs(1) {
            sent += 1;
            probe.mailbox().act(SetGamma(sent));
            probe.mailbox().act(Bump);
            sleep(Duration::from_micros(16_667)).await;
        }
        let seen = probe.until(|seen| seen.actions == sent).await;
        // a restart would tick at once each time: 60 ticks, not the timer's 5 or 6
        assert!(
            (5..=8).contains(&seen.ticks_a),
            "{} ticks in a second of {sent} updates",
            seen.ticks_a
        );
        // each tick saw the latest params
        assert!(seen.params.is_sorted());
        assert!(*seen.params.last().unwrap() > 40);
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn an_items_backoff_error_backs_off_that_item_alone() {
    local(async {
        let mut probe = probe();
        probe.wants(Wants {
            b: true,
            ..Wants::default()
        });
        probe.until(|seen| seen.ticks_b >= 2).await;
        probe.mailbox().act(FailB(true));
        let failing = probe.until(|seen| seen.ticks_a >= 3).await;
        // b fails and backs off; a and the source go on, and the service stays available
        let later = probe
            .until(|seen| seen.ticks_a >= failing.ticks_a + 5)
            .await;
        assert_eq!(later.ticks_b, failing.ticks_b);
        probe.items.send(1).await.unwrap();
        probe.until(|seen| seen.items == [1]).await;
        assert!(available(&probe.running.spawned.availability.borrow()));
        // b comes back after its backoff once its reads work again
        probe.mailbox().act(FailB(false));
        probe.until(|seen| seen.ticks_b > later.ticks_b).await;
        // any other error ends the run, and the supervisor restarts it
        probe.items.send(0).await.unwrap();
        let failed = probe.until_available(unavailable).await;
        assert_eq!(failed.reason(), Some(UnavailableReason::Restarting));
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_backoff_error_outside_a_work_item_restarts_the_run() {
    local(async {
        let mut probe = probe();
        probe.until_available(available).await;
        probe.mailbox().act(Fail(ProbeError::Flaky));
        let failed = probe.until_available(unavailable).await;
        assert_eq!(failed.reason(), Some(UnavailableReason::Restarting));
        probe.until_available(available).await;
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn held_work_is_taken_while_wanted_and_let_go_after_and_at_the_end() {
    local(async {
        let probe = probe();
        let held = Wants {
            held: true,
            ..Wants::default()
        };
        probe.wants(held.clone());
        probe.logged("take", 1).await;
        probe.wants(Wants::default());
        probe.logged("release", 1).await;
        probe.wants(held);
        probe.logged("take", 2).await;
        let log = Arc::clone(&probe.log);
        probe.running.shutdown().await;
        // the stop let it go, as an async drop
        assert_eq!(*log.lock().unwrap(), ["take", "release", "take", "release"]);
    })
    .await;
}

#[tokio::test]
async fn held_work_is_let_go_when_the_run_fails_or_panics() {
    local(async {
        let probe = probe();
        probe.wants(Wants {
            held: true,
            ..Wants::default()
        });
        probe.logged("take", 1).await;
        // a failed run lets go before the restart takes it again
        probe.items.send(0).await.unwrap();
        probe.logged("take", 2).await;
        assert_eq!(probe.log(), ["take", "release", "take"]);
        // so does a panicking one
        probe.items.send(13).await.unwrap();
        probe.logged("take", 3).await;
        assert_eq!(probe.log(), ["take", "release", "take", "release", "take"]);
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_start_cut_short_by_the_stop_is_let_go_too() {
    local(async {
        let probe = probe();
        probe.wants(Wants {
            slow_lease: true,
            ..Wants::default()
        });
        probe.logged("take slowly", 1).await;
        let log = Arc::clone(&probe.log);
        probe.running.shutdown().await;
        assert_eq!(*log.lock().unwrap(), ["take slowly", "release slowly"]);
    })
    .await;
}

#[tokio::test]
async fn a_held_start_that_fails_is_let_go_before_it_starts_again() {
    local(async {
        let probe = probe();
        probe.wants(Wants {
            fail_lease: true,
            ..Wants::default()
        });
        probe.logged("take and fail", 2).await;
        assert_eq!(
            probe.log()[..3],
            ["take and fail", "release failed", "take and fail"]
        );
        probe.wants(Wants::default());
        probe.logged("release failed", 2).await;
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_hangs_is_given_up_on_after_its_grace() {
    local(async {
        let probe = probe();
        probe.wants(Wants {
            stuck: true,
            ..Wants::default()
        });
        probe.logged("take stuck", 1).await;
        let stopping = Instant::now();
        probe.running.shutdown().await;
        let took = stopping.elapsed();
        assert!(
            took >= Duration::from_secs(1) && took < Duration::from_millis(1_100),
            "{took:?}"
        );
    })
    .await;
}

/// Held items whose stops take their time, hang or panic.
struct Letting {
    log: Arc<Mutex<Vec<&'static str>>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a probe's wishes are flags, as a view's are"
)]
struct LettingWants {
    hang: bool,
    panic: bool,
    slow: bool,
    plain: bool,
}

impl Letting {
    fn log(&self, entry: &'static str) {
        self.log.lock().unwrap().push(entry);
    }

    fn take(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("take");
    }

    async fn hang(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("hanging");
        pending::<()>().await;
    }

    fn panic(&mut self, _ctx: &mut Ctx<Self>) {
        panic!("a stop that panics");
    }

    async fn release_slowly(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("releasing");
        sleep(Duration::from_millis(300)).await;
        self.log("released");
    }

    fn release(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("plain released");
    }
}

impl Actor for Letting {
    const NAME: &'static str = "letting";
    type Config = Arc<Mutex<Vec<&'static str>>>;
    type State = ();
    type Wants = LettingWants;
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    async fn start(log: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            log: Arc::clone(log),
        })
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        let wants = &demand.wants;
        if wants.hang {
            work.hold("hang", Self::take, Self::hang);
        }
        if wants.panic {
            work.hold("panic", Self::take, Self::panic);
        }
        if wants.slow {
            work.hold("slow", Self::take, Self::release_slowly);
        }
        if wants.plain {
            work.hold("plain", Self::take, Self::release);
        }
        work
    }
}

async fn logged_in(log: &Mutex<Vec<&'static str>>, entry: &'static str) {
    timeout(PATIENCE, async {
        while !log.lock().unwrap().contains(&entry) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{entry} never logged: {:?}", log.lock().unwrap()));
}

#[tokio::test(start_paused = true)]
async fn an_item_that_leaves_the_work_as_the_service_stops_gets_the_grace() {
    local(async {
        let log = Arc::<Mutex<Vec<&'static str>>>::default();
        let running = Local::<Letting>::start(Arc::clone(&log));
        running.spawned.mailbox.demand(wished(LettingWants {
            slow: true,
            ..LettingWants::default()
        }));
        logged_in(&log, "take").await;
        running
            .spawned
            .mailbox
            .demand(wished(LettingWants::default()));
        logged_in(&log, "releasing").await;
        running.shutdown().await;
        assert_eq!(*log.lock().unwrap(), ["take", "releasing", "released"]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_hangs_or_panics_costs_the_others_none_of_their_grace() {
    local(async {
        let log = Arc::<Mutex<Vec<&'static str>>>::default();
        let running = Local::<Letting>::start(Arc::clone(&log));
        running.spawned.mailbox.demand(wished(LettingWants {
            hang: true,
            panic: true,
            plain: true,
            ..LettingWants::default()
        }));
        timeout(PATIENCE, async {
            while log.lock().unwrap().len() < 3 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let stopping = Instant::now();
        running.shutdown().await;
        assert!(
            stopping.elapsed() <= Duration::from_secs(1),
            "within the grace"
        );
        assert_eq!(
            *log.lock().unwrap(),
            ["take", "take", "take", "hanging", "plain released"]
        );
    })
    .await;
}

#[tokio::test]
async fn answers_are_stored_per_ask_and_dropped_with_it() {
    local(async {
        let probe = probe();
        let mailbox = probe.mailbox().clone();
        let mut snapshot = probe.running.spawned.snapshot.clone();
        mailbox.demand(Demand {
            wants: Wants::default(),
            queries: vec!["wlan0".to_owned(), "eth0".to_owned()],
        });
        let answered = |snapshot: &SnapshotOf<Probe>| snapshot.answers.len();
        timeout(PATIENCE, async {
            while answered(&snapshot.borrow_and_update()) < 2 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(snapshot.borrow().answers.get(&"wlan0".to_owned()), Some(&5));
        mailbox.demand(Demand {
            wants: Wants::default(),
            queries: vec!["eth0".to_owned()],
        });
        timeout(PATIENCE, async {
            while answered(&snapshot.borrow_and_update()) != 1 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_source_that_makes_a_future_per_poll_is_unsupported_its_items_wait_for_another_wake() {
    local(async {
        let mut probe = probe();
        probe.wants(Wants {
            bell: true,
            ..Wants::default()
        });
        sleep(Duration::from_millis(300)).await;
        let quiet = probe.seen();
        probe.bell.notify_one();
        sleep(Duration::from_millis(300)).await;
        // the future that held the waker was dropped after its poll: the ring waits
        assert_eq!(probe.seen().rung, quiet.rung);
        probe.mailbox().act(Bump);
        probe.until(|seen| seen.rung == quiet.rung + 1).await;
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_panicking_handler_restarts_the_service_from_fresh_state() {
    local(async {
        let mut probe = probe();
        probe.mailbox().act(SetGamma(5));
        probe.until(|seen| seen.params.last() == Some(&5)).await;
        probe.mailbox().act(Panic);
        let failed = probe.until_available(unavailable).await;
        assert_eq!(
            failed,
            Availability::Unavailable {
                reason: UnavailableReason::Restarting,
                detail: "panicked: a handler that panics".to_owned(),
            }
        );
        assert_eq!(probe.seen().gammas, [5], "the last state stays meanwhile");
        probe.until_available(available).await;
        // a fresh actor: no gamma set, its own ticks
        let fresh = probe
            .until(|seen| seen.gammas.is_empty() && seen.ticks_a >= 1)
            .await;
        assert_eq!(fresh.params.first(), Some(&0));
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_panicking_call_or_job_is_a_retry_of_the_run() {
    local(async {
        let mut probe = probe();
        probe.mailbox().act(CallThatPanics);
        let failed = probe.until_available(unavailable).await;
        assert_eq!(failed.reason(), Some(UnavailableReason::Restarting));
        probe.until_available(available).await;
        probe.mailbox().act(JobThatPanics);
        let failed = probe.until_available(unavailable).await;
        assert_eq!(failed.reason(), Some(UnavailableReason::Restarting));
        probe.until_available(available).await;
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_panicking_source_handler_is_a_retry_of_the_run() {
    local(async {
        let mut probe = probe();
        probe.items.send(13).await.unwrap();
        let failed = probe.until_available(unavailable).await;
        assert_eq!(failed.reason(), Some(UnavailableReason::Restarting));
        probe.until_available(available).await;
        probe.items.send(2).await.unwrap();
        probe.until(|seen| seen.items == [2]).await;
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn demand_comes_before_an_action_sent_after_it() {
    local(async {
        let mut probe = probe();
        probe.until_available(available).await;
        probe.wants(Wants {
            held: true,
            ..Wants::default()
        });
        probe.mailbox().act(Check);
        let seen = probe.until(|seen| !seen.checks.is_empty()).await;
        assert_eq!(
            seen.checks,
            [true],
            "the action found the work its wishes call for"
        );
        probe.running.shutdown().await;
    })
    .await;
}

/// Actions that say which demand they were sent after, from another thread, with each demand's
/// wish and query alike.
struct Order {
    reconciled: Cell<u32>,
    results: Vec<bool>,
    /// A demand whose wish and query differed: two halves of two sends.
    torn: Cell<bool>,
}

struct Expect(u32);
impl ActionType for Expect {
    const WAITS: bool = true;
}

impl Order {
    fn expect(&mut self, Expect(wants): Expect, ctx: &mut Ctx<Self>) {
        // demand is the latest value: at least the one sent before this action
        self.results
            .push(self.reconciled.get() >= wants && !self.torn.get());
        ctx.publish(self.results.clone());
    }
}

impl Actor for Order {
    const NAME: &'static str = "order";
    const QUEUE: usize = 4096;
    type Config = ();
    type State = Vec<bool>;
    type Wants = u32;
    type Query = u32;
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::expect);
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            reconciled: Cell::new(0),
            results: Vec::new(),
            torn: Cell::new(false),
        })
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        self.reconciled.set(demand.wants);
        if demand.wants != 0 && demand.queries != [demand.wants] {
            self.torn.set(true);
        }
        Work::new()
    }
}

#[tokio::test]
async fn demand_from_another_thread_is_read_whole_before_every_action_sent_after_it() {
    local(async {
        let running = Local::<Order>::start(());
        let mut snapshot = running.spawned.snapshot.clone();
        until_available(&mut running.spawned.availability.clone(), available).await;
        let mailbox = running.spawned.mailbox.clone();
        let sender = std::thread::spawn(move || {
            for wants in 1..=2_000 {
                mailbox.demand(Demand {
                    wants,
                    queries: vec![wants],
                });
                mailbox.act(Expect(wants));
            }
        });
        timeout(PATIENCE, async {
            while snapshot.borrow_and_update().len() < 2_000 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        sender.join().unwrap();
        let missed = snapshot.borrow().iter().filter(|seen| !**seen).count();
        assert_eq!(
            missed, 0,
            "actions handled before the demand sent before them, or wishes apart from their queries"
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_command_sent_while_unavailable_is_dropped_and_a_setter_waits_its_bound() {
    local(async {
        let mut probe = probe();
        // the actor hasn't run yet: these wait while it starts
        for gamma in 1..=3 {
            probe.mailbox().act(SetGamma(gamma));
        }
        probe.mailbox().act(Secret("stale"));
        probe.mailbox().act(Bump);
        let seen = probe.until(|seen| seen.actions == 1).await;
        assert_eq!(
            seen.gammas,
            [3],
            "a newer value replaced the ones that waited"
        );
        probe.mailbox().act(Secret("fresh"));
        let seen = probe.until(|seen| !seen.secrets.is_empty()).await;
        assert_eq!(seen.secrets, ["fresh"]);
        probe.running.shutdown().await;
    })
    .await;
}

#[test]
fn the_queue_is_bounded_and_drops_what_must_not_reach_a_restarted_service() {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let drain = |queue: &Queue, cx: &mut Context<'_>| {
        let mut names = Vec::new();
        while let Poll::Ready(action) = queue.poll_next(cx) {
            names.push(action.name);
        }
        names
    };
    let queue = Queue::new(
        "queue-test",
        4,
        Duration::from_secs(10),
        Attempts::new(Duration::from_secs(10), Arc::new(|| {})),
    );
    for _ in 0..6 {
        queue.push(BoxedAction::new(Bump));
    }
    queue.push(BoxedAction::new(Secret("x")));
    assert_eq!(
        drain(&queue, &mut cx),
        ["Bump"; 4],
        "bounded, and a secret is refused while unavailable"
    );
    queue.set_available(true);
    queue.push(BoxedAction::new(Secret("x")));
    queue.push(BoxedAction::new(Bump));
    queue.drop_stale();
    assert_eq!(
        drain(&queue, &mut cx),
        ["Bump"],
        "a failed run drops the secret"
    );
    queue.close();
    queue.push(BoxedAction::new(Bump));
    assert_eq!(drain(&queue, &mut cx), Vec::<&str>::new());
}

#[tokio::test(start_paused = true)]
async fn an_expired_setter_is_dropped_when_the_actor_pops_it() {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let queue = Queue::new(
        "wait-test",
        4,
        Duration::from_secs(5),
        Attempts::new(Duration::from_secs(5), Arc::new(|| {})),
    );
    queue.push(BoxedAction::new(SetGamma(1)));
    queue.push(BoxedAction::new(Slow(2)));
    tokio::time::advance(Duration::from_secs(5)).await;
    queue.push(BoxedAction::new(SetGamma(3)));
    // the two that waited past the bound are gone; the newer one waits its own
    tokio::time::advance(Duration::from_secs(4)).await;
    queue.set_available(true);
    let Poll::Ready(action) = queue.poll_next(&mut cx) else {
        panic!("the newer setter waits within its bound");
    };
    assert_eq!(action.name, "SetGamma");
    assert!(
        queue.poll_next(&mut cx).is_pending(),
        "the expired ones are gone"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_run_keeps_a_setter_and_starts_its_bound() {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let queue = Queue::new(
        "restart-test",
        4,
        Duration::from_secs(5),
        Attempts::new(Duration::from_secs(5), Arc::new(|| {})),
    );
    queue.set_available(true);
    queue.push(BoxedAction::new(SetGamma(1)));
    queue.push(BoxedAction::new(Secret("x")));
    queue.set_available(false);
    queue.drop_stale();
    tokio::time::advance(Duration::from_secs(6)).await;
    queue.set_available(true);
    assert!(
        queue.poll_next(&mut cx).is_pending(),
        "the command went at the failure, the setter at its bound"
    );
}

/// A chain of held items: each start makes the next one part of the work.
struct Chain {
    level: u32,
    work_for_calls: Cell<u32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Levels {
    level: u32,
    work_for_calls: u32,
}

impl Chain {
    fn up(&mut self, ctx: &mut Ctx<Self>) {
        self.level += 1;
        ctx.publish(Levels {
            level: self.level,
            work_for_calls: self.work_for_calls.get(),
        });
    }

    fn up_keyed(&mut self, _key: &u32, ctx: &mut Ctx<Self>) {
        self.up(ctx);
    }

    fn down(&mut self, _ctx: &mut Ctx<Self>) {}

    fn down_keyed(&mut self, _key: &u32, _ctx: &mut Ctx<Self>) {}
}

impl Actor for Chain {
    const NAME: &'static str = "chain";
    type Config = ();
    type State = Levels;
    /// 1: a chain of three; 2: an item whose start changes its own key, which never settles.
    type Wants = u8;
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            level: 0,
            work_for_calls: Cell::new(0),
        })
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        self.work_for_calls.update(|n| n + 1);
        let mut work = Work::new();
        match demand.wants {
            1 => {
                work.hold("a", Self::up, Self::down);
                if self.level >= 1 {
                    work.hold("b", Self::up, Self::down);
                }
                if self.level >= 2 {
                    work.hold("c", Self::up, Self::down);
                }
            }
            2 => {
                work.hold_for("spin", self.level, Self::up_keyed, Self::down_keyed);
            }
            _ => {}
        }
        work
    }
}

async fn until_level(snapshot: &mut watch::Receiver<SnapshotOf<Chain>>, level: u32) -> Levels {
    timeout(PATIENCE, async {
        while snapshot.borrow_and_update().level < level {
            snapshot.changed().await.unwrap();
        }
    })
    .await
    .expect("the level never came");
    // whatever else runs has run by now
    sleep(Duration::from_millis(100)).await;
    snapshot.borrow().value.as_ref().clone()
}

#[tokio::test]
async fn work_reconciles_to_a_fixed_point_after_its_starts() {
    local(async {
        let running = Local::<Chain>::start(());
        let mut snapshot = running.spawned.snapshot.clone();
        running.spawned.mailbox.demand(wished(1));
        let levels = until_level(&mut snapshot, 3).await;
        // the wish came before the start: one round each for a, b and c, and c's start saw three
        assert_eq!(
            levels,
            Levels {
                level: 3,
                work_for_calls: 3
            }
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn work_that_never_settles_stops_after_eight_rounds_and_the_actor_goes_on() {
    local(async {
        let running = Local::<Chain>::start(());
        let mut snapshot = running.spawned.snapshot.clone();
        running.spawned.mailbox.demand(wished(2));
        let levels = until_level(&mut snapshot, 8).await;
        assert_eq!(
            levels,
            Levels {
                level: 8,
                work_for_calls: 8
            },
            "eight rounds, then the reconciliation gave up until the next event"
        );
        running.spawned.mailbox.demand(wished(3));
        running.spawned.mailbox.demand(wished(2));
        assert_eq!(until_level(&mut snapshot, 16).await.level, 16);
        running.shutdown().await;
    })
    .await;
}

/// Two streams that are always ready, and the order their items were handled in.
struct Fair {
    a: mpsc::UnboundedReceiver<()>,
    b: mpsc::UnboundedReceiver<()>,
    order: Vec<char>,
}

type FairEnds = Mutex<Option<(mpsc::UnboundedReceiver<()>, mpsc::UnboundedReceiver<()>)>>;

impl Fair {
    fn a_said(&mut self, (): (), ctx: &mut Ctx<Self>) {
        self.order.push('a');
        ctx.publish(self.order.clone());
    }

    fn b_said(&mut self, (): (), ctx: &mut Ctx<Self>) {
        self.order.push('b');
        ctx.publish(self.order.clone());
    }
}

impl Actor for Fair {
    const NAME: &'static str = "fair";
    type Config = FairEnds;
    type State = Vec<char>;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    async fn start(config: &FairEnds, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        let (a, b) = config.lock().unwrap().take().unwrap();
        Ok(Self {
            a,
            b,
            order: Vec::new(),
        })
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("a", |fair| &mut fair.a, Self::a_said).events(
            "b",
            |fair| &mut fair.b,
            Self::b_said,
        );
        work
    }
}

#[tokio::test]
async fn ready_items_take_turns_so_a_busy_one_starves_none() {
    local(async {
        let (a, a_end) = mpsc::unbounded_channel();
        let (b, b_end) = mpsc::unbounded_channel();
        for _ in 0..50 {
            a.send(()).unwrap();
            b.send(()).unwrap();
        }
        let running = Local::<Fair>::start(Mutex::new(Some((a_end, b_end))));
        let mut snapshot = running.spawned.snapshot.clone();
        timeout(PATIENCE, async {
            while snapshot.borrow_and_update().len() < 100 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let first: Vec<char> = snapshot.borrow().iter().copied().take(20).collect();
        let b_said = first.iter().filter(|source| **source == 'b').count();
        assert!((9..=11).contains(&b_said), "{first:?}");
        running.shutdown().await;
    })
    .await;
}

/// An actor whose start publishes what the windows need when it runs.
struct Eager;

impl Actor for Eager {
    const NAME: &'static str = "eager";
    type Config = ();
    type State = bool;
    type Wants = bool;
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    async fn start((): &(), ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        ctx.publish(*ctx.needs().wants());
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[tokio::test]
async fn start_sees_what_the_windows_need_when_it_runs() {
    local(async {
        let running = Local::<Eager>::start(());
        running.spawned.mailbox.demand(wished(true));
        let mut snapshot = running.spawned.snapshot.clone();
        timeout(
            PATIENCE,
            snapshot.wait_for(|state| state.value.as_ref() == &true),
        )
        .await
        .expect("start didn't see the demand")
        .unwrap();
        running.shutdown().await;
    })
    .await;
}

/// A stream in an `Option` that a handler fills.
struct Lazy {
    spare: Option<mpsc::UnboundedReceiver<u32>>,
    late: Option<mpsc::UnboundedReceiver<u32>>,
    seen: Vec<u32>,
}

type LazyEnd = Mutex<Option<mpsc::UnboundedReceiver<u32>>>;

struct Take;
impl ActionType for Take {
    const WAITS: bool = true;
}

impl Lazy {
    fn take(&mut self, _: Take, _ctx: &mut Ctx<Self>) {
        self.late = self.spare.take();
    }

    fn said(&mut self, item: u32, ctx: &mut Ctx<Self>) {
        self.seen.push(item);
        ctx.publish(self.seen.clone());
    }
}

impl Actor for Lazy {
    const NAME: &'static str = "lazy";
    type Config = LazyEnd;
    type State = Vec<u32>;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::take);
    }

    async fn start(config: &LazyEnd, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            spare: config.lock().unwrap().take(),
            late: None,
            seen: Vec::new(),
        })
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("late", |lazy| &mut lazy.late, Self::said);
        work
    }
}

#[tokio::test]
async fn an_option_of_a_stream_waits_while_none_and_is_followed_once_a_handler_fills_it() {
    local(async {
        let (sender, receiver) = mpsc::unbounded_channel();
        sender.send(1).unwrap();
        let running = Local::<Lazy>::start(Mutex::new(Some(receiver)));
        let mut snapshot = running.spawned.snapshot.clone();
        sleep(Duration::from_millis(50)).await;
        assert!(
            snapshot.borrow_and_update().is_empty(),
            "nothing before it is there"
        );
        running.spawned.mailbox.act(Take);
        timeout(PATIENCE, async {
            while snapshot.borrow_and_update().is_empty() {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        sender.send(2).unwrap();
        timeout(PATIENCE, async {
            while snapshot.borrow_and_update().len() < 2 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(*snapshot.borrow().value, [1, 2]);
        running.shutdown().await;
    })
    .await;
}

/// A timer with a stop hook, held work with params with an update hook and without, a deadline,
/// and a followed process.
struct Kinds {
    log: Arc<Mutex<Vec<String>>>,
    deadline: Option<Instant>,
    wall_deadline: Option<SystemTime>,
    stdin: Option<ChildStdin>,
}

#[derive(Debug, Clone, PartialEq, Default)]
struct KindsWants {
    meter: Option<u32>,
    gamma: Option<u32>,
    plain: Option<u32>,
    failing: Option<u32>,
    helper: Option<&'static str>,
    /// A timer with params and a held item with a key.
    unit: bool,
    /// A held item with params.
    keyless: bool,
}

struct Scan;
impl ActionType for Scan {
    const WAITS: bool = true;
}
struct ScanWall;
impl ActionType for ScanWall {
    const WAITS: bool = true;
}

#[derive(Debug, thiserror::Error)]
#[error("the helper ended")]
struct HelperEnded;

impl Recover for HelperEnded {
    fn recovery(&self) -> Recovery {
        Recovery::Backoff
    }
}

impl Kinds {
    fn log(&self, entry: String) {
        self.log.lock().unwrap().push(entry);
    }

    fn tick(&mut self, params: &u32, _ctx: &mut Ctx<Self>) {
        self.log(format!("tick {params}"));
    }

    fn drop_meter(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("stop".to_owned());
    }

    fn lease(&mut self, gamma: &u32, _ctx: &mut Ctx<Self>) {
        self.log(format!("lease {gamma}"));
    }

    fn release(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("release".to_owned());
    }

    fn release_output(&mut self, output: &&'static str, _ctx: &mut Ctx<Self>) {
        self.log(format!("release {output}"));
    }

    fn release_gamma(&mut self, gamma: &u32, _ctx: &mut Ctx<Self>) {
        self.log(format!("release {gamma}"));
    }

    fn take(&mut self, output: &&'static str, _ctx: &mut Ctx<Self>) {
        self.log(format!("take {output}"));
    }

    #[expect(
        clippy::unused_async,
        reason = "the async kind of a hook that leaves out `()`"
    )]
    async fn count_stopped(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("count stopped".to_owned());
    }

    fn release_keyless(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("release keyless".to_owned());
    }

    fn lease_failing(&mut self, gamma: &u32, _ctx: &mut Ctx<Self>) -> Result<(), HelperEnded> {
        self.log(format!("fail {gamma}"));
        Err(HelperEnded)
    }

    fn scan(&mut self, _: Scan, _ctx: &mut Ctx<Self>) {
        // a new deadline each time, which the item takes in place
        self.deadline = Some(Instant::now() + Duration::from_millis(20));
    }

    fn scanned(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("scanned".to_owned());
    }

    fn scan_wall(&mut self, _: ScanWall, _ctx: &mut Ctx<Self>) {
        self.wall_deadline = Some(SystemTime::now() + Duration::from_millis(150));
    }

    fn scanned_wall(&mut self, _ctx: &mut Ctx<Self>) {
        self.log("scanned wall".to_owned());
    }

    fn take_keyless(&mut self, params: &u32, _ctx: &mut Ctx<Self>) {
        self.log(format!("take keyless {params}"));
    }

    async fn helper(
        &mut self,
        command: &&'static str,
        event: ProcessEvent,
        _ctx: &mut Ctx<Self>,
    ) -> Result<(), HelperEnded> {
        match event {
            ProcessEvent::Started(stdin) => {
                self.log(format!("started {command}"));
                self.stdin = stdin;
                if let Some(stdin) = &mut self.stdin {
                    // a helper that reads no input may be gone already
                    let _unread = stdin.write_all(b"two\n").await;
                }
                Ok(())
            }
            ProcessEvent::Line(line) => {
                self.log(format!("line {line}"));
                Ok(())
            }
            ProcessEvent::Ended(_error) => {
                self.log("ended".to_owned());
                Err(HelperEnded)
            }
        }
    }
}

impl Actor for Kinds {
    const NAME: &'static str = "kinds";
    type Config = Arc<Mutex<Vec<String>>>;
    type State = ();
    type Wants = KindsWants;
    type Query = ();
    type Answer = ();
    type Error = HelperEnded;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::scan).action(Self::scan_wall);
    }

    async fn start(log: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            log: Arc::clone(log),
            deadline: None,
            wall_deadline: None,
            stdin: None,
        })
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        if let Some(rate) = demand.wants.meter {
            work.every_with("meter", Duration::from_secs(3600), rate, Self::tick)
                .on_stop(Self::drop_meter);
        }
        if let Some(gamma) = demand.wants.gamma {
            work.hold_with("gamma", gamma, Self::lease, Self::release);
        }
        if let Some(gamma) = demand.wants.plain {
            work.hold_for("plain", gamma, Self::lease, Self::release_gamma);
        }
        if let Some(gamma) = demand.wants.failing {
            work.hold_with("failing", gamma, Self::lease_failing, Self::release);
        }
        work.at("scan", self.deadline, Self::scanned);
        work.at_wall("scan-wall", self.wall_deadline, Self::scanned_wall);
        if demand.wants.keyless {
            work.hold_with("keyless", 5, Self::take_keyless, Self::release_keyless);
        }
        if demand.wants.unit {
            work.every_with("count", Duration::from_secs(3600), 7, Self::tick)
                .on_stop(Self::count_stopped);
            work.hold_for("bare", "eDP-2", Self::take, Self::release_output);
        }
        if let Some(command) = demand.wants.helper {
            work.process(
                "helper",
                command,
                Process::shell(command).keep_stdin(),
                Self::helper,
            );
        }
        work
    }
}

struct Kinded {
    running: Local<Kinds>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Kinded {
    fn start() -> Self {
        let log = Arc::<Mutex<Vec<String>>>::default();
        Self {
            running: Local::start(Arc::clone(&log)),
            log,
        }
    }

    fn wants(&self, wants: KindsWants) {
        self.running.spawned.mailbox.demand(wished(wants));
    }

    async fn logged(&self, done: impl Fn(&[String]) -> bool) -> Vec<String> {
        timeout(PATIENCE, async {
            loop {
                let log = self.log.lock().unwrap().clone();
                if done(&log) {
                    return log;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never logged: {:?}", self.log.lock().unwrap()))
    }
}

#[tokio::test]
async fn a_timer_runs_its_stop_hook_when_it_leaves_the_work_and_at_the_end() {
    local(async {
        let kinds = Kinded::start();
        kinds.wants(KindsWants {
            meter: Some(1),
            ..KindsWants::default()
        });
        kinds.logged(|log| log.len() == 1).await;
        // params change in place: no stop, and no tick before the next multiple
        kinds.wants(KindsWants {
            meter: Some(2),
            ..KindsWants::default()
        });
        sleep(Duration::from_millis(100)).await;
        kinds.wants(KindsWants::default());
        let log = kinds.logged(|log| log.len() == 2).await;
        assert_eq!(log, ["tick 1", "stop"]);
        kinds.wants(KindsWants {
            meter: Some(3),
            ..KindsWants::default()
        });
        kinds.logged(|log| log.len() == 3).await;
        let log = Arc::clone(&kinds.log);
        kinds.running.shutdown().await;
        assert_eq!(*log.lock().unwrap(), ["tick 1", "stop", "tick 3", "stop"]);
    })
    .await;
}

#[tokio::test]
async fn a_timer_with_params_and_a_keyed_hold_run_their_hooks() {
    local(async {
        let kinds = Kinded::start();
        kinds.wants(KindsWants {
            unit: true,
            ..KindsWants::default()
        });
        let log = kinds.logged(|log| log.len() == 2).await;
        assert_eq!(log, ["take eDP-2", "tick 7"]);
        kinds.wants(KindsWants::default());
        let log = kinds.logged(|log| log.len() == 4).await;
        assert_eq!(log[2..], ["count stopped", "release eDP-2"]);
        kinds.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn held_params_start_again_in_place_and_a_new_key_restarts() {
    local(async {
        let kinds = Kinded::start();
        for gamma in [6500, 6400, 6300] {
            kinds.wants(KindsWants {
                gamma: Some(gamma),
                ..KindsWants::default()
            });
            sleep(Duration::from_millis(20)).await;
        }
        let log = kinds.logged(|log| log.len() == 3).await;
        assert_eq!(log, ["lease 6500", "lease 6400", "lease 6300"]);
        kinds.log.lock().unwrap().clear();
        for gamma in [1, 2] {
            kinds.wants(KindsWants {
                plain: Some(gamma),
                ..KindsWants::default()
            });
            sleep(Duration::from_millis(20)).await;
        }
        let log = kinds.logged(|log| log.len() == 4).await;
        assert_eq!(log, ["release", "lease 1", "release 1", "lease 2"]);
        kinds.running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_held_item_that_backs_off_keeps_its_pause_through_new_params() {
    local(async {
        let kinds = Kinded::start();
        kinds.wants(KindsWants {
            failing: Some(1),
            ..KindsWants::default()
        });
        kinds.logged(|log| log.len() == 1).await;
        kinds.wants(KindsWants {
            failing: Some(2),
            ..KindsWants::default()
        });
        sleep(Duration::from_millis(100)).await;
        assert_eq!(
            *kinds.log.lock().unwrap(),
            ["fail 1"],
            "the new params wait out the pause of the start that failed"
        );
        let log = kinds.logged(|log| log.len() == 3).await;
        assert_eq!(log[1..], ["release", "fail 2"], "then stop, start");
        kinds.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_deadline_fires_once_and_again_when_it_moves() {
    local(async {
        let kinds = Kinded::start();
        kinds.running.spawned.mailbox.act(Scan);
        kinds.logged(|log| log.len() == 1).await;
        sleep(Duration::from_millis(100)).await;
        assert_eq!(kinds.log.lock().unwrap().len(), 1, "fired once");
        kinds.running.spawned.mailbox.act(Scan);
        kinds.logged(|log| log.len() == 2).await;
        kinds.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_hold_with_params_takes_them_in_its_start() {
    local(async {
        let kinds = Kinded::start();
        kinds.wants(KindsWants {
            keyless: true,
            ..KindsWants::default()
        });
        kinds.logged(|log| log == ["take keyless 5"]).await;
        kinds.wants(KindsWants::default());
        kinds.logged(|log| log.len() == 2).await;
        assert_eq!(kinds.log.lock().unwrap()[1], "release keyless");
        kinds.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_wall_clock_deadline_fires_once_and_not_before_it() {
    local(async {
        let kinds = Kinded::start();
        let asked = Instant::now();
        kinds.running.spawned.mailbox.act(ScanWall);
        kinds.logged(|log| log == ["scanned wall"]).await;
        assert!(asked.elapsed() >= Duration::from_millis(140), "fired early");
        sleep(Duration::from_millis(100)).await;
        assert_eq!(kinds.log.lock().unwrap().len(), 1, "fired once");
        kinds.running.shutdown().await;
    })
    .await;
}

/// Whether the process `pid` is gone, or only a zombie that its parent hasn't reaped.
fn gone(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
        Err(_) => true,
    }
}

#[tokio::test]
async fn a_followed_process_hands_over_its_lines_and_stops_with_its_item() {
    local(async {
        let kinds = Kinded::start();
        kinds.wants(KindsWants {
            helper: Some("echo $$; echo one; exec cat"),
            ..KindsWants::default()
        });
        let log = kinds.logged(|log| log.len() == 4).await;
        let pid = log
            .get(1)
            .and_then(|line| line.strip_prefix("line "))
            .unwrap()
            .to_owned();
        assert_eq!(log[2], "line one");
        assert_eq!(log[3], "line two", "its stdin reached it");
        // the actor holds its stdin, so it ignores its pipes closing: killed after the patience
        kinds.wants(KindsWants::default());
        timeout(PATIENCE, async {
            while !gone(&pid) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the process outlived its item");
        kinds.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_process_whose_handler_backs_off_on_its_end_starts_again() {
    local(async {
        let kinds = Kinded::start();
        kinds.wants(KindsWants {
            helper: Some("echo hi"),
            ..KindsWants::default()
        });
        let log = kinds
            .logged(|log| log.iter().filter(|entry| *entry == "line hi").count() == 2)
            .await;
        assert_eq!(
            log[..4],
            ["started echo hi", "line hi", "ended", "started echo hi"]
        );
        kinds.running.shutdown().await;
    })
    .await;
}

/// How often a [`Counting`] key was compared, in the one test that uses it.
static COMPARED: AtomicU32 = AtomicU32::new(0);

/// A query that counts its comparisons.
#[derive(Debug, Clone)]
struct Counting(u32);

impl Hash for Counting {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl PartialEq for Counting {
    fn eq(&self, other: &Self) -> bool {
        COMPARED.fetch_add(1, Ordering::SeqCst);
        self.0 == other.0
    }
}

impl Eq for Counting {}

/// A held item per ask, which answers it, beside a source of events.
struct Many {
    events: mpsc::UnboundedReceiver<()>,
}

impl Many {
    fn hold(&mut self, ask: &Counting, ctx: &mut Ctx<Self>) {
        ctx.answer_any(ask, ask.0);
    }

    fn let_go(&mut self, _ask: &Counting, _ctx: &mut Ctx<Self>) {}

    fn event(&mut self, (): (), ctx: &mut Ctx<Self>) {
        ctx.update(|events| *events += 1);
    }
}

impl Actor for Many {
    const NAME: &'static str = "many";
    type Config = Mutex<Option<mpsc::UnboundedReceiver<()>>>;
    type State = u32;
    type Wants = ();
    type Query = Counting;
    type Answer = u32;
    type Error = std::convert::Infallible;

    async fn start(config: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        let events = config.lock().unwrap().take().unwrap();
        Ok(Self { events })
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("events", |many| &mut many.events, Self::event);
        for ask in &demand.queries {
            work.hold_for("hold", ask.clone(), Self::hold, Self::let_go);
        }
        work
    }
}

#[tokio::test]
async fn an_event_costs_one_comparison_per_ask() {
    const ASKS: u32 = 300;
    local(async {
        let (events, received) = mpsc::unbounded_channel();
        let running = Local::<Many>::start(Mutex::new(Some(received)));
        let mut snapshot = running.spawned.snapshot.clone();
        running.spawned.mailbox.demand(Demand {
            wants: (),
            queries: (0..ASKS).map(Counting).collect(),
        });
        timeout(PATIENCE, async {
            while snapshot.borrow_and_update().answers.len() < ASKS as usize {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        COMPARED.store(0, Ordering::SeqCst);
        events.send(()).unwrap();
        timeout(PATIENCE, async {
            while *snapshot.borrow_and_update().value == 0 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        // the handler, the work's rebuild, its diff and the flush: the diff's one per item
        let compared = COMPARED.load(Ordering::SeqCst);
        assert!(
            compared <= ASKS + ASKS / 10,
            "{compared} comparisons for an event at {ASKS} asks"
        );
        running.shutdown().await;
    })
    .await;
}

/// A stream over a channel, which ends when its senders are gone.
struct Channeled {
    events: mpsc::UnboundedReceiver<()>,
}

impl Channeled {
    fn event(&mut self, (): (), ctx: &mut Ctx<Self>) {
        ctx.update(|events| *events += 1);
    }
}

impl Actor for Channeled {
    const NAME: &'static str = "channeled";
    type Config = Mutex<Option<mpsc::UnboundedReceiver<()>>>;
    type State = u32;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    async fn start(config: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        let (_gone, fresh) = mpsc::unbounded_channel();
        let events = config.lock().unwrap().take().unwrap_or(fresh);
        Ok(Self { events })
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("events", |channeled| &mut channeled.events, Self::event);
        work
    }
}

#[tokio::test]
async fn a_stream_over_a_channel_without_senders_ends_the_run_as_a_retry() {
    local(async {
        let (events, received) = mpsc::unbounded_channel();
        let running = Local::<Channeled>::start(Mutex::new(Some(received)));
        let mut availability = running.spawned.availability.clone();
        timeout(PATIENCE, availability.wait_for(available))
            .await
            .unwrap()
            .unwrap();
        events.send(()).unwrap();
        drop(events);
        let failed = timeout(PATIENCE, availability.wait_for(unavailable))
            .await
            .unwrap()
            .unwrap()
            .clone();
        assert_eq!(failed.reason(), Some(UnavailableReason::Restarting));
        assert_eq!(
            failed,
            Availability::Unavailable {
                reason: UnavailableReason::Restarting,
                detail: "`events` ended, so nothing more can come".to_owned(),
            }
        );
        running.shutdown().await;
    })
    .await;
}

#[test]
fn an_answer_to_a_query_that_just_left_is_never_published() {
    let asking = |queries: Vec<String>| {
        Arc::new(Demand {
            wants: Wants::default(),
            queries,
        })
    };
    let (demand, demanded) = watch::channel(asking(vec!["wlan0".to_owned()]));
    let (sender, published) = watch::channel(SnapshotOf::<Probe>::default());
    let events = Arc::new(events::EventQueue::new("probe", 4));
    let mut ctx = Ctx::<Probe>::running(
        sender,
        events,
        Arc::default(),
        Attempts::new(Probe::WAIT, Arc::new(|| {})),
        1,
    );
    ctx.track(&demanded.borrow());
    ctx.answer_any(&"wlan0".to_owned(), 5);
    // the binding leaves while the handler that answers runs
    demand.send_replace(asking(Vec::new()));
    ctx.flush(&demanded);
    assert!(!published.has_changed().unwrap(), "nothing to publish");
    ctx.answer_any(&"wlan0".to_owned(), 5);
    assert_eq!(
        ctx.answered_any(&"wlan0".to_owned()),
        None,
        "nobody asks it"
    );
}

#[tokio::test]
async fn events_drop_the_oldest_when_full_and_end_with_the_actor() {
    let queue = Arc::new(events::EventQueue::new("events-test", 3));
    let mut events = Events::new(Arc::clone(&queue));
    queue.send((1..=5_u32).map(|number| Box::new(number) as BoxedEvent));
    queue.close();
    queue.send([Box::new(6_u32) as BoxedEvent]);
    let mut received = Vec::new();
    while let Some(event) = events.next().await {
        received.extend(event.downcast_ref::<u32>().copied());
    }
    assert_eq!(received, [3, 4, 5], "the newest kept, none after the end");
}

/// A state that counts its copies.
#[derive(Debug, Default)]
struct Counted {
    value: u32,
    copies: Arc<AtomicU32>,
}

impl Clone for Counted {
    fn clone(&self) -> Self {
        self.copies.fetch_add(1, Ordering::SeqCst);
        Self {
            value: self.value,
            copies: Arc::clone(&self.copies),
        }
    }
}

impl PartialEq for Counted {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value && Arc::ptr_eq(&self.copies, &other.copies)
    }
}

/// Publishes a new state, moved in.
struct Fresh(u32);
impl ActionType for Fresh {
    const WAITS: bool = true;
}

/// Changes the state in place by this much.
struct Change(u32);
impl ActionType for Change {
    const WAITS: bool = true;
}

/// An actor that keeps no copy of its state.
struct Copies;

impl Copies {
    fn fresh(&mut self, Fresh(value): Fresh, ctx: &mut Ctx<Self>) {
        let copies = Arc::clone(&ctx.published().copies);
        ctx.publish(Counted { value, copies });
    }

    fn change(&mut self, Change(by): Change, ctx: &mut Ctx<Self>) {
        ctx.update(|state| state.value += by);
    }
}

impl Actor for Copies {
    const NAME: &'static str = "copies";
    type Config = Arc<AtomicU32>;
    type State = Counted;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::fresh).action(Self::change);
    }

    async fn start(copies: &Arc<AtomicU32>, ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        ctx.publish(Counted {
            value: 0,
            copies: Arc::clone(copies),
        });
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

async fn until_counted(snapshot: &mut watch::Receiver<SnapshotOf<Copies>>, value: u32) {
    timeout(PATIENCE, async {
        while snapshot.borrow_and_update().value.value != value {
            snapshot.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_publish_copies_nothing_and_a_change_copies_once() {
    local(async {
        let copies = Arc::new(AtomicU32::new(0));
        let running = Local::<Copies>::start(Arc::clone(&copies));
        let mut snapshot = running.spawned.snapshot.clone();
        let mailbox = &running.spawned.mailbox;
        mailbox.act(Fresh(1));
        until_counted(&mut snapshot, 1).await;
        assert_eq!(copies.load(Ordering::SeqCst), 0, "a state moved in");
        mailbox.act(Change(1));
        until_counted(&mut snapshot, 2).await;
        assert_eq!(
            copies.load(Ordering::SeqCst),
            1,
            "copied once, while the windows hold the one published"
        );
        mailbox.act(Change(0));
        mailbox.act(Fresh(3));
        until_counted(&mut snapshot, 3).await;
        assert_eq!(copies.load(Ordering::SeqCst), 2);
        running.shutdown().await;
    })
    .await;
}

/// An actor whose costs a test reads.
struct Metered;

impl Metered {
    fn bump(&mut self, _: Bump, ctx: &mut Ctx<Self>) {
        ctx.publish(ctx.published() + 1);
    }

    fn tick(&mut self, ctx: &mut Ctx<Self>) {
        ctx.publish(ctx.published() + 100);
    }
}

impl Actor for Metered {
    const NAME: &'static str = "metered";
    type Config = ();
    type State = u32;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::bump);
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.every("sample", Duration::from_secs(3600), Self::tick);
        work
    }
}

#[tokio::test]
async fn costs_are_rows_per_handler_and_item_and_go_with_the_service() {
    local(async {
        let running = Local::<Metered>::start(());
        let mut snapshot = running.spawned.snapshot.clone();
        running.spawned.mailbox.act(Bump);
        timeout(PATIENCE, async {
            while *snapshot.borrow_and_update().value != 101 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let row = crate::service_metrics()
            .into_iter()
            .find(|row| row.name == "metered")
            .unwrap();
        let mut names: Vec<&str> = row.parts.iter().map(|part| part.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Bump", "sample", "start"]);
        assert!(row.parts.iter().all(|part| part.runs == 1));
        assert!(row.polls >= 1);
        // what runs now, as the work describes it
        assert_eq!(
            row.work,
            [crate::WorkState {
                item: "sample[()](3600s, ())".into(),
                state: "running".into(),
            }]
        );
        running.shutdown().await;
        assert!(
            !crate::service_metrics()
                .iter()
                .any(|row| row.name == "metered"),
            "pruned when the service stopped"
        );
    })
    .await;
}

/// An actor whose runs fail as its script says, for the supervisor's rules on paused time.
struct Flaky;

/// Fails the run that takes it.
struct Break;
impl ActionType for Break {
    const WAITS: bool = true;
}

impl Flaky {
    fn break_down(&mut self, _: Break, _ctx: &mut Ctx<Self>) -> Result<(), FlakyError> {
        Err(FlakyError::Broke(std::io::Error::other("broken")))
    }
}

#[derive(Debug, thiserror::Error)]
enum FlakyError {
    #[error("the connection broke")]
    Broke(#[source] std::io::Error),
    #[error("{0} is missing")]
    Missing(&'static str),
}

impl Recover for FlakyError {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Broke(_) => Recovery::Retry,
            Self::Missing(_) => Recovery::Unavailable,
        }
    }
}

#[derive(Clone, Copy)]
enum Step {
    Fail,
    Refused,
    Missing,
    Hang,
    Run,
}

type Jobs = std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>;

struct Script {
    steps: fn(u32) -> Step,
    starts: Mutex<Vec<Instant>>,
    attempt: AtomicU32,
    /// What each wait for the backend was told the cause was.
    causes: Mutex<Vec<String>>,
    backend: Notify,
    /// The backend returns at once.
    back_at_once: bool,
    /// Where a start sends a blocking job it never runs.
    jobs: Mutex<Option<Jobs>>,
}

impl Script {
    fn new(steps: fn(u32) -> Step, back_at_once: bool) -> Arc<Self> {
        Arc::new(Self {
            steps,
            starts: Mutex::default(),
            attempt: AtomicU32::new(0),
            causes: Mutex::default(),
            backend: Notify::new(),
            back_at_once,
            jobs: Mutex::default(),
        })
    }

    fn gaps(&self) -> Vec<Duration> {
        let starts = self.starts.lock().unwrap();
        starts
            .array_windows()
            .map(|[before, after]| after.duration_since(*before))
            .collect()
    }
}

impl Actor for Flaky {
    const NAME: &'static str = "flaky";
    type Config = Arc<Script>;
    type State = ();
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = FlakyError;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::break_down);
    }

    async fn start(script: &Arc<Script>, _ctx: &mut Ctx<Self>) -> Result<Self, FlakyError> {
        script.starts.lock().unwrap().push(Instant::now());
        let attempt = script.attempt.fetch_add(1, Ordering::SeqCst);
        let jobs = script.jobs.lock().unwrap().take();
        if let Some(jobs) = jobs {
            // made inside the service's task, so it counts for the service until dropped
            jobs.send(Box::new(crate::counted(|| ()))).unwrap();
        }
        match (script.steps)(attempt) {
            Step::Fail => Err(FlakyError::Broke(std::io::Error::other("reset"))),
            Step::Refused => Err(FlakyError::Broke(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied,
            ))),
            Step::Missing => Err(FlakyError::Missing("the bus")),
            Step::Hang => pending().await,
            Step::Run => Ok(Self),
        }
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }

    async fn wait_for_backend(script: &Arc<Script>, cause: &FlakyError) -> Result<(), FlakyError> {
        script.causes.lock().unwrap().push(cause.to_string());
        if !script.back_at_once {
            script.backend.notified().await;
        }
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn retry_backs_off_from_half_a_second_doubling_up_to_half_a_minute() {
    local(async {
        let script = Script::new(|_| Step::Fail, false);
        let running = Local::<Flaky>::start(Arc::clone(&script));
        sleep(Duration::from_secs(200)).await;
        let gaps: Vec<u128> = script
            .gaps()
            .iter()
            .take(9)
            .map(Duration::as_millis)
            .collect();
        assert_eq!(
            gaps,
            [
                500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn every_run_starts_as_starting_and_a_refused_access_is_no_permission() {
    local(async {
        let script = Script::new(
            |attempt| {
                if attempt == 0 {
                    Step::Refused
                } else {
                    Step::Hang
                }
            },
            false,
        );
        let mut running = Local::<Flaky>::start(Arc::clone(&script));
        let availability = &mut running.spawned.availability;
        let failed = until_available(availability, unavailable).await;
        assert_eq!(failed.reason(), Some(UnavailableReason::NoPermission));
        until_available(availability, |now| *now == Availability::Starting).await;
        assert_eq!(script.starts.lock().unwrap().len(), 2);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_backoff_resets_only_after_a_stable_minute() {
    local(async {
        // three failures, a run of 61 s that fails, then failures again
        let script = Script::new(
            |attempt| match attempt {
                3 => Step::Run,
                _ => Step::Fail,
            },
            false,
        );
        let mut running = Local::<Flaky>::start(Arc::clone(&script));
        until_available(&mut running.spawned.availability, available).await;
        sleep(Duration::from_secs(61)).await;
        // the run that lasted a minute fails: the next try comes after the first delay again
        running.spawned.mailbox.act(Break);
        sleep(Duration::from_secs(3)).await;
        let gaps = script.gaps();
        assert_eq!(
            gaps[..5],
            [
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_millis(61_500),
                Duration::from_secs(1)
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn unavailable_waits_for_the_backend_with_its_cause_and_without_restarts() {
    local(async {
        let script = Script::new(
            |attempt| {
                if attempt == 0 {
                    Step::Missing
                } else {
                    Step::Run
                }
            },
            false,
        );
        let mut running = Local::<Flaky>::start(Arc::clone(&script));
        let failed = until_available(&mut running.spawned.availability, unavailable).await;
        assert_eq!(failed.reason(), Some(UnavailableReason::NotRunning));
        sleep(Duration::from_secs(3_600)).await;
        assert_eq!(
            script.starts.lock().unwrap().len(),
            1,
            "no restart on a timer"
        );
        assert_eq!(*script.causes.lock().unwrap(), ["the bus is missing"]);
        script.backend.notify_one();
        until_available(&mut running.spawned.availability, available).await;
        assert_eq!(script.starts.lock().unwrap().len(), 2);
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_backend_that_returns_at_once_and_fails_again_backs_off() {
    local(async {
        let script = Script::new(|_| Step::Missing, true);
        let running = Local::<Flaky>::start(Arc::clone(&script));
        sleep(Duration::from_secs(5)).await;
        let gaps = script.gaps();
        assert_eq!(
            gaps.first(),
            Some(&Duration::ZERO),
            "the first return is trusted"
        );
        assert_eq!(
            gaps[1..4],
            [
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2)
            ]
        );
        running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_stop_waits_for_the_services_blocking_jobs_only_up_to_their_grace() {
    local(async {
        let script = Script::new(|_| Step::Run, false);
        let (jobs, held) = std::sync::mpsc::channel();
        *script.jobs.lock().unwrap() = Some(jobs);
        let mut running = Local::<Flaky>::start(Arc::clone(&script));
        until_available(&mut running.spawned.availability, available).await;
        // a job handed out and never run stays in flight
        let job = held.recv().unwrap();
        let stopping = Instant::now();
        running.shutdown().await;
        let took = stopping.elapsed();
        assert!(
            took >= Duration::from_secs(5) && took < Duration::from_millis(5_100),
            "{took:?}"
        );
        drop(job);
    })
    .await;
}

/// An actor that can't watch its backend, which is never there.
struct Unwatched;

impl Actor for Unwatched {
    const NAME: &'static str = "unwatched";
    type Config = Arc<Mutex<Vec<Instant>>>;
    type State = ();
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = FlakyError;

    async fn start(starts: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, FlakyError> {
        starts.lock().unwrap().push(Instant::now());
        Err(FlakyError::Missing("the socket"))
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[tokio::test(start_paused = true)]
async fn a_backend_that_isnt_watched_is_tried_again_after_a_backoff() {
    local(async {
        let starts = Arc::<Mutex<Vec<Instant>>>::default();
        let running = Local::<Unwatched>::start(Arc::clone(&starts));
        sleep(Duration::from_secs(5)).await;
        let gaps: Vec<Duration> = starts
            .lock()
            .unwrap()
            .array_windows()
            .map(|[before, after]| after.duration_since(*before))
            .collect();
        assert_eq!(
            gaps[..4],
            [
                Duration::ZERO,
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2)
            ]
        );
        running.shutdown().await;
    })
    .await;
}

/// An actor whose table of handlers can't be made.
struct Unhandled;

impl Actor for Unhandled {
    const NAME: &'static str = "unhandled";
    type Config = ();
    type State = ();
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(_handlers: &mut Handlers<Self>) {
        panic!("a table that panics");
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

/// An actor whose drop panics.
struct Brittle;

impl Drop for Brittle {
    fn drop(&mut self) {
        panic!("a drop that panics");
    }
}

impl Brittle {
    fn break_down(&mut self, _: Break, _ctx: &mut Ctx<Self>) -> Result<(), FlakyError> {
        Err(FlakyError::Broke(std::io::Error::other("broken")))
    }
}

impl Actor for Brittle {
    const NAME: &'static str = "brittle";
    type Config = ();
    type State = ();
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = FlakyError;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::break_down);
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, FlakyError> {
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[tokio::test(start_paused = true)]
async fn a_panic_making_the_handlers_or_dropping_the_actor_is_a_failed_run() {
    local(async {
        let mut unhandled = Local::<Unhandled>::start(());
        let failed = until_available(&mut unhandled.spawned.availability, unavailable).await;
        assert_eq!(
            failed,
            Availability::Unavailable {
                reason: UnavailableReason::Restarting,
                detail: "panicked: a table that panics".to_owned(),
            }
        );
        unhandled.shutdown().await;

        let mut brittle = Local::<Brittle>::start(());
        until_available(&mut brittle.spawned.availability, available).await;
        brittle.spawned.mailbox.act(Break);
        until_available(&mut brittle.spawned.availability, unavailable).await;
        until_available(&mut brittle.spawned.availability, available).await;
        assert!(!brittle.spawned.handle.is_stopped(), "supervised still");
        brittle.shutdown().await;
    })
    .await;
}

/// An actor whose `start` is a plain `fn` that panics, before it returns its future, on its
/// first run.
struct PanicsEarly;

impl Actor for PanicsEarly {
    const NAME: &'static str = "panics-early";
    type Config = AtomicU32;
    type State = ();
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn start(
        runs: &AtomicU32,
        _ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Self::Error>> {
        assert!(
            runs.fetch_add(1, Ordering::SeqCst) > 0,
            "a start that panics"
        );
        ready(Ok(Self))
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[tokio::test(start_paused = true)]
async fn a_start_that_panics_before_it_returns_its_future_restarts_the_service() {
    local(async {
        let mut early = Local::<PanicsEarly>::start(AtomicU32::new(0));
        let failed = until_available(&mut early.spawned.availability, unavailable).await;
        assert_eq!(
            failed,
            Availability::Unavailable {
                reason: UnavailableReason::Restarting,
                detail: "panicked: a start that panics".to_owned(),
            }
        );
        until_available(&mut early.spawned.availability, available).await;
        early.shutdown().await;
    })
    .await;
}

/// An actor that counts its `work_for` calls and starts a task that doesn't touch it.
struct Reconciled {
    reconciled: Arc<AtomicU32>,
}

impl Reconciled {
    fn nap(&mut self, _: Tap, ctx: &mut Ctx<Self>) {
        ctx.task(async |_: ActorRef<Self>| sleep(Duration::from_secs(1)).await);
    }
}

impl Actor for Reconciled {
    const NAME: &'static str = "reconciled";
    type Config = Arc<AtomicU32>;
    type State = ();
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::nap);
    }

    async fn start(reconciled: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            reconciled: Arc::clone(reconciled),
        })
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        self.reconciled.fetch_add(1, Ordering::SeqCst);
        Work::new()
    }
}

#[tokio::test(start_paused = true)]
async fn a_turn_of_a_task_that_never_touches_the_actor_doesnt_reconcile() {
    local(async {
        let reconciled = Arc::new(AtomicU32::new(0));
        let service = Local::<Reconciled>::start(Arc::clone(&reconciled));
        service.spawned.mailbox.act(Tap);
        service.spawned.mailbox.settled().await;
        let before = reconciled.load(Ordering::SeqCst);
        // the task ends in a turn of its own
        sleep(Duration::from_secs(2)).await;
        assert_eq!(reconciled.load(Ordering::SeqCst), before);
        service.shutdown().await;
    })
    .await;
}

/// An actor whose action hands its `ActorRef` to a future that no task polls.
struct Outsider {
    heard: Arc<AtomicU32>,
}

impl Outsider {
    fn hand_out(&mut self, _: Tap, ctx: &mut Ctx<Self>) {
        ctx.task(async |actor: ActorRef<Self>| {
            tokio::task::spawn_local(async move {
                sleep(Duration::from_secs(1)).await;
                actor
                    .with(|outsider: &mut Self, _| {
                        outsider.heard.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await;
            });
        });
    }
}

impl Actor for Outsider {
    const NAME: &'static str = "outsider";
    type Config = Arc<AtomicU32>;
    type State = ();
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::hand_out);
    }

    async fn start(heard: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            heard: Arc::clone(heard),
        })
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[tokio::test(start_paused = true)]
async fn a_with_from_a_future_outside_the_tasks_runs_without_another_event() {
    local(async {
        let heard = Arc::new(AtomicU32::new(0));
        let service = Local::<Outsider>::start(Arc::clone(&heard));
        service.spawned.mailbox.act(Tap);
        service.spawned.mailbox.settled().await;
        sleep(Duration::from_secs(2)).await;
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        service.shutdown().await;
    })
    .await;
}

/// A stream that is always ready beside actions that wait, and the order they were handled in.
struct Turns {
    items: mpsc::UnboundedReceiver<()>,
    order: Vec<char>,
}

impl Turns {
    fn item(&mut self, (): (), ctx: &mut Ctx<Self>) {
        self.order.push('i');
        ctx.publish(self.order.clone());
    }

    fn tap(&mut self, _: Tap, ctx: &mut Ctx<Self>) {
        self.order.push('a');
        ctx.publish(self.order.clone());
    }
}

impl Actor for Turns {
    const NAME: &'static str = "turns";
    type Config = Mutex<Option<mpsc::UnboundedReceiver<()>>>;
    type State = Vec<char>;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::tap);
    }

    async fn start(config: &Self::Config, _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        let items = config.lock().unwrap().take().unwrap();
        Ok(Self {
            items,
            order: Vec::new(),
        })
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("items", |turns| &mut turns.items, Self::item);
        work
    }
}

#[tokio::test]
async fn actions_take_turns_with_items_and_calls() {
    local(async {
        let (items, received) = mpsc::unbounded_channel();
        let running = Local::<Turns>::start(Mutex::new(Some(received)));
        for _ in 0..8 {
            items.send(()).unwrap();
            running.spawned.mailbox.act(Tap);
        }
        let mut snapshot = running.spawned.snapshot.clone();
        timeout(PATIENCE, async {
            while snapshot.borrow_and_update().len() < 16 {
                snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let order: String = snapshot.borrow().iter().collect();
        assert_eq!(order, "aiaiaiaiaiaiaiai");
        running.shutdown().await;
    })
    .await;
}

#[test]
fn a_refused_access_in_the_chain_is_no_permission() {
    let refused = FlakyError::Broke(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    assert_eq!(
        supervise::reason_of(&refused, Recovery::Retry),
        UnavailableReason::NoPermission
    );
    let broke = FlakyError::Broke(std::io::Error::other("reset"));
    assert_eq!(
        supervise::reason_of(&broke, Recovery::Retry),
        UnavailableReason::Restarting
    );
    assert_eq!(
        supervise::reason_of(&FlakyError::Missing("x"), Recovery::Unavailable),
        UnavailableReason::NotRunning
    );
    assert_eq!(
        supervise::reason_of(&broke, Recovery::Backoff),
        UnavailableReason::Restarting
    );
}

/// An actor on the services thread, which says where it runs.
struct Echo {
    thread: Option<String>,
}

impl Echo {
    fn tap(&mut self, _: Tap, ctx: &mut Ctx<Self>) {
        ctx.publish(self.thread.clone());
    }
}

impl Actor for Echo {
    const NAME: &'static str = "echo";
    type Config = ();
    type State = Option<String>;
    type Wants = ();
    type Query = ();
    type Answer = ();
    type Error = std::convert::Infallible;

    fn handlers(handlers: &mut Handlers<Self>) {
        handlers.action(Self::tap);
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Self::Error> {
        Ok(Self {
            thread: std::thread::current().name().map(str::to_owned),
        })
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

#[test]
fn actors_run_on_the_services_thread_until_it_stops() {
    let thread = ServicesThread::start().unwrap();
    let services = thread.services();
    let mut spawned = services.spawn::<Echo>(()).unwrap();
    spawned.mailbox.act(Tap);
    let shown = thread.runtime().block_on(async {
        timeout(PATIENCE, async {
            while spawned.snapshot.borrow_and_update().value.is_none() {
                spawned.snapshot.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        spawned.snapshot.borrow().value.as_ref().clone()
    });
    assert_eq!(shown.as_deref(), Some("services"));
    thread.stop();
    assert!(spawned.handle.is_stopped());
    assert_matches!(services.spawn::<Echo>(()), Err(crate::Error::ServicesGone));
}

#[test]
fn a_wall_wait_wakes_the_services_thread_once() {
    fn switches() -> u32 {
        std::fs::read_to_string("/proc/thread-self/status")
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    let thread = ServicesThread::start().unwrap();
    let woke = thread.runtime().block_on(async {
        thread
            .runtime()
            .spawn(async {
                let before = switches();
                crate::wall_sleep::wait_wall(Duration::from_millis(300)).await;
                switches() - before
            })
            .await
            .unwrap()
    });
    thread.stop();
    assert_eq!(woke, 1);
}

#[tokio::test]
async fn the_published_work_shows_the_params_an_item_took_in_place() {
    local(async {
        let kinds = Kinded::start();
        let described = |rate: u32| {
            let wanted = format!("meter[()](3600s, {rate})");
            move || {
                crate::service_metrics()
                    .into_iter()
                    .find(|row| row.name == "kinds")
                    .is_some_and(|row| row.work.iter().any(|work| work.item == wanted))
            }
        };
        for rate in [1, 2] {
            kinds.wants(KindsWants {
                meter: Some(rate),
                ..KindsWants::default()
            });
            let shown = described(rate);
            timeout(PATIENCE, async {
                while !shown() {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("the work never showed rate {rate}"));
        }
        kinds.running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn quiet_waits_for_a_call_in_flight_and_settled_does_not() {
    local(async {
        let mut probe = probe();
        probe.until_available(available).await;
        probe.mailbox().act(Slow(1));
        probe.mailbox().settled().await;
        assert!(
            timeout(Duration::from_secs(10), probe.mailbox().quiet())
                .await
                .is_err(),
            "quiet while the 20 s call is out"
        );
        timeout(Duration::from_secs(30), probe.mailbox().quiet())
            .await
            .expect("the call ended, so the actor is quiet");
        assert_eq!(probe.seen().slow, [1], "its result was handled first");
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn quiet_waits_for_a_tasks_call_and_not_for_its_until() {
    local(async {
        let mut probe = probe();
        probe.until_available(available).await;
        probe.mailbox().act(TaskCall(1));
        probe.mailbox().settled().await;
        assert!(
            timeout(Duration::from_secs(10), probe.mailbox().quiet())
                .await
                .is_err(),
            "quiet while the task's 20 s call is out"
        );
        timeout(Duration::from_secs(30), probe.mailbox().quiet())
            .await
            .expect("the call ended");
        assert_eq!(probe.seen().slow, [1]);
        probe.mailbox().act(TaskParked);
        timeout(PATIENCE, probe.mailbox().quiet())
            .await
            .expect("a task that waits for the state holds nothing");
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn quiet_ignores_a_call_that_began_before_the_action() {
    local(async {
        let mut probe = probe();
        probe.until_available(available).await;
        probe.mailbox().act(Forever);
        probe.mailbox().settled().await;
        probe.mailbox().act(Slow(2));
        timeout(Duration::from_secs(30), probe.mailbox().quiet())
            .await
            .expect("the action's own call ended, the call from before is not waited for");
        assert_eq!(probe.seen().slow, [2]);
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn quiet_ignores_a_blocking_job_that_began_before_the_action() {
    local(async {
        let probe = probe();
        let (open, gate) = std::sync::mpsc::channel::<()>();
        probe.mailbox().act(HeldJob(Arc::new(Mutex::new(gate))));
        probe.mailbox().settled().await;
        probe.mailbox().act(Bump);
        timeout(PATIENCE, probe.mailbox().quiet())
            .await
            .expect("the job from before is not waited for");
        open.send(()).unwrap();
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn quiet_waits_for_the_queue_and_is_at_once_when_nothing_is_out() {
    local(async {
        let probe = probe();
        for _ in 0..3 {
            probe.mailbox().act(Bump);
        }
        timeout(PATIENCE, probe.mailbox().quiet())
            .await
            .expect("quiet");
        assert_eq!(probe.seen().actions, 3);
        timeout(PATIENCE, probe.mailbox().quiet())
            .await
            .expect("quiet again, with nothing sent");
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_settled_asked_just_after_a_demand_does_not_resolve_on_an_earlier_look() {
    local(async {
        let probe = probe();
        timeout(PATIENCE, probe.mailbox().settled())
            .await
            .expect("settled");
        for round in 1..=50 {
            probe.wants(Wants {
                held: true,
                ..Wants::default()
            });
            timeout(PATIENCE, probe.mailbox().settled())
                .await
                .expect("settled");
            assert_eq!(probe.log().len(), 2 * round - 1, "the lease is taken");
            probe.wants(Wants::default());
            timeout(PATIENCE, probe.mailbox().settled())
                .await
                .expect("settled");
            assert_eq!(probe.log().len(), 2 * round, "the lease is released");
        }
        probe.running.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn quiet_waits_for_a_blocking_job_the_service_started_by_itself() {
    local(async {
        let probe = probe();
        let (open, gate) = std::sync::mpsc::channel::<()>();
        probe.mailbox().act(HeldJob(Arc::new(Mutex::new(gate))));
        timeout(PATIENCE, probe.mailbox().settled())
            .await
            .expect("settled");
        let mut quiet = pin!(probe.mailbox().quiet());
        let mut cx = Context::from_waker(std::task::Waker::noop());
        // the actor looks again for the ask, and the job is out
        sleep(Duration::from_millis(50)).await;
        assert!(quiet.as_mut().poll(&mut cx).is_pending(), "the job is out");
        open.send(()).unwrap();
        timeout(PATIENCE, quiet)
            .await
            .expect("quiet once the job has finished");
        probe.running.shutdown().await;
    })
    .await;
}

struct Listed(std::collections::VecDeque<u32>);

impl futures_core::Stream for Listed {
    type Item = u32;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<u32>> {
        Poll::Ready(self.0.pop_front())
    }
}

#[test]
fn a_streamed_stream_yields_its_items_and_ends_when_it_does() {
    let mut cx = Context::from_waker(std::task::Waker::noop());
    let mut streamed = Streamed(Listed([1, 2].into()));
    assert_eq!(streamed.poll_next(&mut cx), Poll::Ready(Some(1)));
    assert_eq!(streamed.poll_next(&mut cx), Poll::Ready(Some(2)));
    assert_eq!(streamed.poll_next(&mut cx), Poll::Ready(None));
    const { assert!(<Streamed<Listed> as PollNext>::CLOSED_ENDS) };
}
