//! Supervision: an actor's runs, one after the other, with backoff and availability, and what a
//! run does from its start to its end.

use std::any::Any;
use std::error::Error as StdError;
use std::fmt;
use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument as _, debug, error, info, info_span, warn};

use super::calls::Panic;
use super::ctx::{Ctx, Done};
use super::events::{EVENTS, EventQueue, Events};
use super::handlers::{BoxedAction, Handlers};
use super::mailbox::{Mailbox, Queue};
use super::running::Running;
use super::tasks::drive;
use super::work::Due;
use super::{Actor, DemandOf, LocalBoxFuture, SnapshotOf, WatchError};
use crate::definition::{Attempts, Shared};
use crate::metrics::{Counters, Registered, jobs_done, metered, timed};
use crate::{Availability, Recover, Recovery, UnavailableReason, error_chain};

const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
// longer than MAX_BACKOFF, so a service failing at the cap doesn't count as stable
const STABLE_PERIOD: Duration = Duration::from_secs(60);
/// How long a stopped service's blocking jobs get to finish before the runtime stops waiting.
const JOB_GRACE: Duration = Duration::from_secs(5);
/// How often one reconciliation calls `work_for` again because a start, stop or update changed
/// the state, before it gives up until the next event.
const ROUNDS: usize = 8;

/// What a caller gets of an actor it started: its mailbox, what it publishes, and a handle that
/// stops it. Any thread.
pub struct Spawned<S: Actor> {
    /// Its actions and demand.
    pub mailbox: Mailbox<S>,
    /// What it publishes: the default until its first run publishes, and the last snapshot while
    /// it is unavailable, so check its availability before trusting it. Clone the snapshot and
    /// let go of the borrow before working with it: the actor's next publish waits for it.
    pub snapshot: watch::Receiver<SnapshotOf<S>>,
    /// Its availability: [`Availability::Starting`] until its first run reports otherwise.
    pub availability: watch::Receiver<Availability>,
    /// What it emits for the windows' handlers, after the state that caused it.
    pub events: Events,
    /// Stops it alone.
    pub handle: ServiceHandle,
    /// How its actions' attempts went: the table the windows read.
    pub attempts: Arc<Attempts>,
}

impl<S: Actor> fmt::Debug for Spawned<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Spawned")
            .field("actor", &S::NAME)
            .finish_non_exhaustive()
    }
}

/// Stops one actor without stopping the rest. Cheap to clone; dropping it leaves the actor
/// running. Any thread.
#[derive(Debug, Clone)]
pub struct ServiceHandle {
    stop: CancellationToken,
    stopped: CancellationToken,
}

impl ServiceHandle {
    /// Tells the actor to stop: the handler that runs is cut short at its next wait, the work
    /// gets 1 s to let go, then its blocking jobs up to 5 s to finish. Returns at once; wait
    /// with [`stopped`](Self::stopped).
    pub fn stop(&self) {
        self.stop.cancel();
    }

    /// Whether the actor has stopped.
    pub fn is_stopped(&self) -> bool {
        self.stopped.is_cancelled()
    }

    /// Resolves once the actor has stopped: its work let go and its blocking jobs finished or
    /// were given up on. Never resolves for an actor that nothing stops.
    pub async fn stopped(&self) {
        self.stopped.cancelled().await;
    }
}

/// The ends of an actor's channels it keeps across runs.
struct Inbox<S: Actor> {
    queue: Arc<Queue>,
    demand: watch::Receiver<Arc<DemandOf<S>>>,
    snapshot: watch::Sender<SnapshotOf<S>>,
    events: Arc<EventQueue>,
    availability: watch::Sender<Availability>,
    attempts: Arc<Attempts>,
    /// The start of the service this inbox belongs to, in the attempts' table.
    epoch: u64,
}

impl<S: Actor> Inbox<S> {
    /// Publishes `availability` unless it is the current one; whether it changed.
    fn set(&self, availability: Availability) -> bool {
        self.queue
            .set_available(availability == Availability::Available);
        self.availability.send_if_modified(|current| {
            let changed = *current != availability;
            *current = availability;
            changed
        })
    }
}

/// What happens once an actor's supervision has ended, however it ended: its queues close, and
/// its handle says it stopped.
struct Ended {
    queue: Arc<Queue>,
    events: Arc<EventQueue>,
    stopped: CancellationToken,
    attempts: Arc<Attempts>,
    epoch: u64,
}

impl Drop for Ended {
    fn drop(&mut self) {
        self.queue.close();
        // what this start left open can't end any more
        self.attempts
            .fail_open(self.epoch, Shared::Unavailable, "the service stopped");
        self.events.close();
        self.stopped.cancel();
    }
}

/// Makes actor `S`'s supervision, to run on a `LocalSet` until `stop` is cancelled. The returned
/// closure is `Send`, so it can travel to the services thread, and makes the future there;
/// dropping it unrun reports the actor stopped.
pub(super) fn launch<S: Actor>(
    config: S::Config,
    stop: CancellationToken,
    attempts: Arc<Attempts>,
) -> (
    impl FnOnce() -> LocalBoxFuture<'static, ()> + Send + 'static,
    Spawned<S>,
) {
    let epoch = attempts.next_epoch();
    let queue = Arc::new(Queue::new(
        S::NAME,
        S::QUEUE,
        S::WAIT,
        Arc::clone(&attempts),
    ));
    let (demand, demanded) = watch::channel(Arc::new(DemandOf::<S>::default()));
    let (snapshot, snapshot_end) = watch::channel(SnapshotOf::<S>::default());
    let (availability, availability_end) = watch::channel(Availability::Starting);
    let events = Arc::new(EventQueue::new(S::NAME, EVENTS));
    let stopped = CancellationToken::new();
    let spawned = Spawned {
        mailbox: Mailbox::new(Arc::clone(&queue), demand),
        snapshot: snapshot_end,
        availability: availability_end,
        events: Events::new(Arc::clone(&events)),
        handle: ServiceHandle {
            stop: stop.clone(),
            stopped: stopped.clone(),
        },
        attempts: Arc::clone(&attempts),
    };
    let ended = Ended {
        queue: Arc::clone(&queue),
        events: Arc::clone(&events),
        stopped,
        attempts: Arc::clone(&attempts),
        epoch,
    };
    let mut inbox = Inbox::<S> {
        queue,
        demand: demanded,
        snapshot,
        events,
        availability,
        attempts,
        epoch,
    };
    let start = move || -> LocalBoxFuture<'static, ()> {
        let span = info_span!("service", name = S::NAME);
        Box::pin(
            async move {
                let _ended = ended;
                let registered = Registered::new(S::NAME);
                let counters = Arc::clone(registered.counters());
                metered(
                    Arc::clone(&counters),
                    supervise::<S>(&config, &mut inbox, &stop, &counters),
                )
                .await;
                // no blocking job of the stopped service may write after it was reported stopped
                if timeout(JOB_GRACE, jobs_done(&counters)).await.is_err() {
                    warn!(
                        grace = ?JOB_GRACE,
                        "a blocking job outlived the stop, not waiting any longer"
                    );
                }
            }
            .instrument(span),
        )
    };
    (start, spawned)
}

/// Why a run ended, other than a stop.
enum Failure<E> {
    Error(E),
    Panic(String),
    /// An item said nothing will come any more (a channel whose senders are gone).
    Closed(String),
}

async fn supervise<S: Actor>(
    config: &S::Config,
    inbox: &mut Inbox<S>,
    stop: &CancellationToken,
    counters: &Arc<Counters>,
) {
    // made by the first run, where a panic in them is caught as the run's
    let mut handlers = None;
    let mut backoff = Backoff::default();
    // the last run was started because the backend's wait resolved
    let mut backend_returned = false;
    loop {
        // an actor started after the shutdown never runs
        if stop.is_cancelled() {
            return;
        }
        inbox.set(Availability::Starting);
        let started = Instant::now();
        let outcome = run::<S>(config, &mut handlers, inbox, stop, counters, started).await;
        if started.elapsed() >= STABLE_PERIOD {
            backoff.reset();
        }
        // a backend that is "back" and fails again at once (a socket that accepts and closes)
        // would otherwise restart the run with no delay for ever
        let hurried = std::mem::take(&mut backend_returned) && started.elapsed() < STABLE_PERIOD;
        let Err(failure) = outcome else {
            return;
        };
        let (reason, recovery, detail) = match &failure {
            Failure::Error(error) => {
                let recovery = error.recovery();
                let reason = error
                    .unavailable_reason()
                    .unwrap_or_else(|| reason_of(error, recovery));
                (reason, recovery, error_chain(error))
            }
            Failure::Panic(message) => (
                UnavailableReason::Restarting,
                Recovery::Retry,
                format!("panicked: {message}"),
            ),
            Failure::Closed(message) => (
                UnavailableReason::Restarting,
                Recovery::Retry,
                message.clone(),
            ),
        };
        inbox.queue.drop_stale();
        info!(target: "atria_test", event = "service_unavailable", service = S::NAME, reason = ?reason);
        inbox.set(Availability::Unavailable {
            reason,
            detail: detail.clone(),
        });
        let delay = if let (Failure::Error(cause), Recovery::Unavailable) = (&failure, recovery) {
            warn!(error = %detail, "unavailable until its backend returns");
            if hurried {
                let delay = backoff.next_delay();
                warn!(restart_in = ?delay, "the backend returned but the run failed again at once");
                if !pause(stop, delay).await {
                    return;
                }
            }
            match stop
                .run_until_cancelled(caught(wait_for_backend::<S>(config, cause)))
                .await
            {
                None => return,
                Some(Ok(Ok(()))) => {
                    backend_returned = true;
                    continue;
                }
                Some(Ok(Err(watch_error))) => {
                    let delay = backoff.next_delay();
                    error!(
                        error = error_chain(&*watch_error),
                        restart_in = ?delay,
                        "can't watch for the backend"
                    );
                    delay
                }
                Some(Err(message)) => {
                    let delay = backoff.next_delay();
                    error!(
                        error = %format!("panicked: {message}"),
                        restart_in = ?delay,
                        "can't watch for the backend"
                    );
                    delay
                }
            }
        } else {
            let delay = backoff.next_delay();
            error!(error = %detail, restart_in = ?delay, "failed");
            delay
        };
        if !pause(stop, delay).await {
            return;
        }
    }
}

/// Sleeps `delay`. `false` when `stop` was cancelled meanwhile.
async fn pause(stop: &CancellationToken, delay: Duration) -> bool {
    stop.run_until_cancelled(sleep(delay)).await.is_some()
}

/// One run: the start, the work and the handlers until a stop or a failure, then the work's
/// stop at whatever end. `Ok` is a stop.
async fn run<S: Actor>(
    config: &S::Config,
    handlers: &mut Option<Handlers<S>>,
    inbox: &mut Inbox<S>,
    stop: &CancellationToken,
    counters: &Arc<Counters>,
    started: Instant,
) -> Result<(), Failure<S::Error>> {
    let handlers = match handlers {
        Some(handlers) => &*handlers,
        None => match catch_unwind(Handlers::<S>::of) {
            Ok(made) => &*handlers.insert(made),
            Err(payload) => return Err(Failure::Panic(panic_message(&*payload).to_owned())),
        },
    };
    let mut ctx = Ctx::running(
        inbox.snapshot.clone(),
        Arc::clone(&inbox.events),
        Arc::clone(counters),
        Arc::clone(&inbox.attempts),
        inbox.epoch,
    );
    ctx.declare_events(handlers.events());
    // `start` sees what the windows need now, and answers to what nobody asks are dropped
    let needed = Arc::clone(&inbox.demand.borrow());
    ctx.track(&needed);
    // `start` may return a future without having run: its body is run inside the guards
    let starting = caught(timed(counters, "start", async {
        S::start(config, &mut ctx).await
    }));
    let mut actor = match stop.run_until_cancelled(starting).await {
        None => return Ok(()),
        Some(Err(message)) => return Err(Failure::Panic(message)),
        Some(Ok(Err(error))) => return Err(Failure::Error(error)),
        Some(Ok(Ok(actor))) => actor,
    };
    ctx.flush(&inbox.demand);
    let mut running = Running::<S>::default();
    let mut outcome = failure(
        caught(reconcile(
            &mut actor,
            &mut ctx,
            &mut running,
            &mut inbox.demand,
            stop,
            counters,
        ))
        .await,
    );
    ctx.flush(&inbox.demand);
    if outcome.is_ok() && !stop.is_cancelled() {
        if inbox.set(Availability::Available) {
            info!(elapsed_ms = started.elapsed().as_millis(), "available");
            info!(target: "atria_test", event = "service_available", service = S::NAME);
        }
        outcome = match caught(serve(
            &mut actor,
            &mut ctx,
            &mut running,
            handlers,
            inbox,
            stop,
            counters,
        ))
        .await
        {
            Ok(served) => served,
            Err(message) => Err(Failure::Panic(message)),
        };
    }
    inbox.queue.set_available(false);
    // the work lets go at every end of a run, as an async drop, each item caught and timed alone
    running.stop_all(&mut actor, &mut ctx, counters).await;
    running.publish(counters);
    ctx.flush(&inbox.demand);
    // what the run took and didn't end can't any more: before the actor's drop, which fails the
    // try it kept as a forgotten one
    if let Err(failure) = &outcome {
        let detail = match failure {
            Failure::Error(error) => error_chain(error),
            Failure::Panic(message) => format!("panicked: {message}"),
            Failure::Closed(message) => message.clone(),
        };
        inbox.attempts.fail_taken(
            inbox.epoch,
            Shared::Unavailable,
            &format!("the service restarted: {detail}"),
        );
    }
    // dropped here, where a panic of a drop leaves the supervision to go on; the tries the drop
    // of the actor ended show once it is done
    let dropping = move || {
        drop((actor, running));
        ctx.flush(&inbox.demand);
        drop(ctx);
    };
    if let Err(payload) = catch_unwind(AssertUnwindSafe(dropping)) {
        error!(
            panic = panic_message(&*payload),
            "the actor's drop panicked"
        );
    }
    outcome
}

fn failure<E>(caught: Result<Result<(), E>, String>) -> Result<(), Failure<E>> {
    match caught {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(Failure::Error(error)),
        Err(message) => Err(Failure::Panic(message)),
    }
}

/// What woke the actor.
enum Event<S: Actor> {
    Stop,
    Demand,
    Action(BoxedAction),
    Done(Option<Done<S>>),
    /// A call's task panicked.
    Panicked(Panic),
    Item(usize, Due),
    /// A task woke, or a task's `with` waits.
    Tasks,
}

/// Serves events until a stop (`Ok`) or a failure.
async fn serve<S: Actor>(
    actor: &mut S,
    ctx: &mut Ctx<S>,
    running: &mut Running<S>,
    handlers: &Handlers<S>,
    inbox: &mut Inbox<S>,
    stop: &CancellationToken,
    counters: &Counters,
) -> Result<(), Failure<S::Error>> {
    let mut after_action = false;
    loop {
        let event = next_event(actor, ctx, running, inbox, stop, counters, after_action).await;
        after_action = matches!(event, Event::Action(_));
        let tasks_turn = matches!(event, Event::Tasks);
        let handled = match event {
            Event::Stop => return Ok(()),
            Event::Demand | Event::Tasks => Some(Ok(())),
            Event::Done(None) => continue,
            // the run fails as a handler's panic does, with the call's own payload
            Event::Panicked(payload) => resume_unwind(payload),
            Event::Action(mut action) => {
                // demand before actions: a window's wishes reach the actor before an action its
                // callback sent after them, even when both came between the polls of the two
                if inbox.demand.has_changed().unwrap_or(false) {
                    reconcile(actor, ctx, running, &mut inbox.demand, stop, counters)
                        .await
                        .map_err(Failure::Error)?;
                    ctx.flush(&inbox.demand);
                }
                if let Some(call) = &action.call {
                    inbox.attempts.taken(call);
                }
                if let Some(entry) = handlers.find(action.id) {
                    debug!(action = entry.name, "action");
                    ctx.current = entry.name;
                    ctx.call = action.call.take();
                    let handling =
                        timed(counters, entry.name, entry.call(actor, action.value, ctx));
                    stop.run_until_cancelled(handling).await
                } else {
                    warn!(
                        action = action.name,
                        "no handler takes this action, dropped"
                    );
                    if let Some(call) = &action.call {
                        inbox
                            .attempts
                            .refuse(call, Shared::Failed, "no handler takes this action");
                    }
                    Some(Ok(()))
                }
            }
            Event::Done(Some(done)) => {
                ctx.current = done.name;
                let handling = timed(counters, done.name, (done.run)(actor, ctx));
                stop.run_until_cancelled(handling).await
            }
            Event::Item(index, due) => {
                stop.run_until_cancelled(running.fire(index, due, actor, ctx, counters))
                    .await
            }
        };
        ctx.current = S::NAME;
        match handled {
            None => return Ok(()),
            Some(Err(failure)) => return Err(Failure::Error(failure)),
            // an action that returned and didn't keep its attempt ended it
            Some(Ok(())) => ctx.end_current(),
        }
        // the tasks go before the flush, so that what they end shows after the state of the turn
        let with_ran = drive(actor, ctx).map_err(Failure::Error)?;
        ctx.flush(&inbox.demand);
        if let Some(why) = ctx.take_ended() {
            return Err(Failure::Closed(why));
        }
        // only a `with` changes the actor in a turn the tasks woke
        if tasks_turn && !with_ran {
            continue;
        }
        reconcile(actor, ctx, running, &mut inbox.demand, stop, counters)
            .await
            .map_err(Failure::Error)?;
        // the work's starts and stops change the state the tasks wait for
        drive(actor, ctx).map_err(Failure::Error)?;
        ctx.flush(&inbox.demand);
    }
}

/// Runs `work_for` and reconciles the work, again while a start, stop or update changed the
/// state, up to [`ROUNDS`] times.
async fn reconcile<S: Actor>(
    actor: &mut S,
    ctx: &mut Ctx<S>,
    running: &mut Running<S>,
    demand: &mut watch::Receiver<Arc<DemandOf<S>>>,
    stop: &CancellationToken,
    counters: &Counters,
) -> Result<(), S::Error> {
    for _ in 0..ROUNDS {
        // shared, and the borrow let go: the UI thread's next demand mustn't wait for `work_for`
        let demand = Arc::clone(&demand.borrow_and_update());
        ctx.track(&demand);
        let work = actor.work_for_needs(ctx.needs());
        let ran = running.reconcile(work, actor, ctx, counters, stop).await;
        running.publish(counters);
        if !ran? || stop.is_cancelled() {
            return Ok(());
        }
    }
    warn!(rounds = ROUNDS, "the work didn't settle");
    Ok(())
}

/// The next thing to handle: a stop, then demand, then actions, call results and items. After an
/// action, call results and items go first once, so a stream of actions can't starve them.
async fn next_event<S: Actor>(
    actor: &mut S,
    ctx: &mut Ctx<S>,
    running: &mut Running<S>,
    inbox: &mut Inbox<S>,
    stop: &CancellationToken,
    counters: &Counters,
    after_action: bool,
) -> Event<S> {
    // these keep their wakers in themselves, so they live for the whole wait
    let mut stopped = pin!(stop.cancelled());
    let mut demanded = pin!(inbox.demand.changed());
    let out = ctx.calls.out();
    let ctx_tasks = &ctx.tasks;
    let tasks_out = ctx_tasks.out();
    let mut done = pin!(ctx.calls.next());
    let queue = &inbox.queue;
    // a finished future isn't polled again: a closed demand channel, or no call out
    let (mut demand_open, mut calls_out) = (true, true);
    poll_fn(|cx| {
        let look = queue.look();
        if stopped.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Event::Stop);
        }
        if demand_open && let Poll::Ready(changed) = demanded.as_mut().poll(cx) {
            if changed.is_ok() {
                return Poll::Ready(Event::Demand);
            }
            demand_open = false;
        }
        if !after_action && let Poll::Ready(action) = queue.poll_next(cx) {
            return Poll::Ready(Event::Action(action));
        }
        if calls_out && let Poll::Ready(next) = done.as_mut().poll(cx) {
            match next {
                Some((_, Ok(done))) => return Poll::Ready(Event::Done(done)),
                Some((_, Err(payload))) => return Poll::Ready(Event::Panicked(payload)),
                None => calls_out = false,
            }
        }
        if ctx_tasks.poll_ready(cx).is_ready() {
            return Poll::Ready(Event::Tasks);
        }
        if let Poll::Ready((index, due)) = running.poll(actor, cx) {
            return Poll::Ready(Event::Item(index, due));
        }
        if after_action && let Poll::Ready(action) = queue.poll_next(cx) {
            return Poll::Ready(Event::Action(action));
        }
        queue.idle(look, |mark| {
            out.after(mark) || tasks_out.after(mark) || counters.jobs_out(mark)
        });
        Poll::Pending
    })
    .await
}

/// What a run that ended as unavailable waits for before it starts again.
async fn wait_for_backend<S: Actor>(
    config: &S::Config,
    cause: &S::Error,
) -> Result<(), WatchError> {
    match S::retry_when(config, cause).into_wait() {
        Some(wait) => wait.await,
        None => S::wait_for_backend(config, cause)
            .await
            .map_err(|error| Box::new(error) as WatchError),
    }
}

/// Runs `future`, catching a panic in any of its polls as its message. The future is dropped
/// after a panic; what it borrowed is left as the panic left it.
pub(super) async fn caught<F: Future>(future: F) -> Result<F::Output, String> {
    let mut future = pin!(future);
    poll_fn(
        |cx| match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => Poll::Ready(Err(panic_message(&*payload).to_owned())),
        },
    )
    .await
}

fn panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message
    } else {
        "(non-text payload)"
    }
}

/// The delay before the next try: 500 ms, doubling with each failure up to 30 s.
#[derive(Debug, Default)]
pub(super) struct Backoff {
    failures: u32,
}

impl Backoff {
    pub(super) fn next_delay(&mut self) -> Duration {
        let delay = INITIAL_BACKOFF
            .saturating_mul(2_u32.saturating_pow(self.failures))
            .min(MAX_BACKOFF);
        self.failures = self.failures.saturating_add(1);
        delay
    }

    pub(super) fn reset(&mut self) {
        self.failures = 0;
    }
}

/// The short reason for a failed run: a refused access is `NoPermission`, otherwise the recovery
/// class says it (a backend that isn't there, or a run that restarts).
pub(super) fn reason_of(error: &(dyn StdError + 'static), recovery: Recovery) -> UnavailableReason {
    let refused = std::iter::successors(Some(error), |&error| error.source()).any(|error| {
        error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
    });
    if refused {
        return UnavailableReason::NoPermission;
    }
    match recovery {
        Recovery::Retry | Recovery::Backoff => UnavailableReason::Restarting,
        Recovery::Unavailable => UnavailableReason::NotRunning,
    }
}

/// An actor run on the current `LocalSet`, for tests: its ends, and its stop.
pub struct Local<S: Actor> {
    /// Its mailbox, snapshot, availability and handle.
    pub spawned: Spawned<S>,
    task: tokio::task::JoinHandle<()>,
}

impl<S: Actor> fmt::Debug for Local<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Local")
            .field("actor", &S::NAME)
            .finish_non_exhaustive()
    }
}

impl<S: Actor> Local<S> {
    /// Starts the actor for `config` on the current `LocalSet`, as the services thread would.
    ///
    /// # Panics
    ///
    /// Like `tokio::task::spawn_local`: outside a `LocalSet`.
    #[must_use]
    pub fn start(config: S::Config) -> Self {
        Self::start_with(config, Attempts::new(S::WAIT, Arc::new(|| {})))
    }

    /// Starts the actor with the table `attempts` for its actions' attempts.
    ///
    /// # Panics
    ///
    /// Like `tokio::task::spawn_local`: outside a `LocalSet`.
    #[must_use]
    pub fn start_with(config: S::Config, attempts: Arc<Attempts>) -> Self {
        let (start, spawned) = launch::<S>(config, CancellationToken::new(), attempts);
        let task = tokio::task::spawn_local(start());
        Self { spawned, task }
    }

    /// Stops the actor and waits until it has.
    pub async fn shutdown(self) {
        self.spawned.handle.stop();
        if let Err(join_error) = self.task.await {
            warn!(error = %join_error, "the actor failed while stopping");
        }
    }
}
