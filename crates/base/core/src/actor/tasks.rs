//! Tasks: flows that wait for the actor's own state, as one `async` block. A task is a local future
//! the actor polls inside its turn, after the handler that started it and before the state is
//! published, so what a task ends (an attempt) shows after the state that caused it.
//!
//! A task reaches the actor through its [`ActorRef`]: [`with`](ActorRef::with) runs a closure on
//! the actor, and [`until`](ActorRef::until) waits for what the actor's state says. Both are
//! answered in the turn, in at most eight rounds, so a task never holds up an action: the
//! rest waits for the next turn, after the actions that came meanwhile.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::future::poll_fn;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};

use tracing::warn;

use super::lane::Lane;
use super::{Actor, Ctx, LocalBoxFuture};
use crate::metrics::{Counters, Out, WorkState};

/// How many times one turn polls the tasks again because a poll, a `with` or an `until` moved
/// another, before it leaves the rest to the next turn.
const ROUNDS: usize = 8;

/// What a task does when it ends: tells `ctx` what it says of its action's attempt, and its
/// error ends the run.
pub(super) type Finish<S> = Box<dyn FnOnce(&mut Ctx<S>) -> Result<(), <S as Actor>::Error>>;

/// A task that hasn't started: it gets its [`ActorRef`] when its lane is free.
pub(super) type Maker<S> = Box<dyn FnOnce(ActorRef<S>) -> LocalBoxFuture<'static, Finish<S>>>;

type Request<S> = Box<dyn FnOnce(&mut S, &mut Ctx<S>) -> Result<(), <S as Actor>::Error>>;

enum Checked {
    Waiting,
    Resolved,
    /// Nothing waits for it any more.
    Abandoned,
}

struct Check<S>(Box<dyn FnMut(&S) -> Checked>);

struct Shared<S: Actor> {
    /// Woken when a request or a check is added from outside the actor's turn.
    hub: Arc<Hub>,
    requests: RefCell<VecDeque<Request<S>>>,
    checks: RefCell<Vec<Check<S>>>,
}

impl<S: Actor> Shared<S> {
    /// Asks every waiting check about `actor`; whether one resolved.
    fn run_checks(&self, actor: &S) -> bool {
        // taken, so that a check can't meet its own list
        let mut checks = std::mem::take(&mut *self.checks.borrow_mut());
        let mut resolved = false;
        checks.retain_mut(|check| match (check.0)(actor) {
            Checked::Waiting => true,
            Checked::Resolved => {
                resolved = true;
                false
            }
            Checked::Abandoned => false,
        });
        let mut registered = self.checks.borrow_mut();
        checks.append(&mut registered);
        *registered = checks;
        resolved
    }
}

/// What a task has of its actor: [`with`](Self::with) and [`until`](Self::until). Cheap to clone;
/// a task is given one.
pub struct ActorRef<S: Actor> {
    shared: Rc<Shared<S>>,
    hold: Rc<Hold>,
}

/// What a task holds a wait for quiet with: out from its submit until it first waits for the
/// actor's state, or ends.
struct Hold {
    out: Arc<Out>,
    start: Cell<Option<u64>>,
}

impl Hold {
    fn release(&self) {
        if let Some(start) = self.start.take() {
            self.out.end(start);
        }
    }
}

/// Releases the hold when the task's slot goes, whatever futures still hold its [`ActorRef`].
struct Release(Rc<Hold>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl<S: Actor> Clone for ActorRef<S> {
    fn clone(&self) -> Self {
        Self {
            shared: Rc::clone(&self.shared),
            hold: Rc::clone(&self.hold),
        }
    }
}

impl<S: Actor> fmt::Debug for ActorRef<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActorRef")
            .field("actor", &S::NAME)
            .finish_non_exhaustive()
    }
}

/// Where the answer to a `with` or an `until` is put, with the waker of the task that waits.
struct Reply<T> {
    value: RefCell<Option<T>>,
    waker: RefCell<Option<Waker>>,
}

impl<T> Reply<T> {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            value: RefCell::new(None),
            waker: RefCell::new(None),
        })
    }

    fn set(&self, value: T) {
        *self.value.borrow_mut() = Some(value);
        if let Some(waker) = self.waker.borrow_mut().take() {
            waker.wake();
        }
    }

    fn poll(&self, cx: &mut Context<'_>) -> Poll<T> {
        if let Some(value) = self.value.borrow_mut().take() {
            return Poll::Ready(value);
        }
        *self.waker.borrow_mut() = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl<S: Actor> ActorRef<S> {
    /// Runs `f` on the actor at its next turn and returns what it returns. An `Err` ends the run,
    /// and the task with it, as a handler's error does.
    pub async fn with<T: 'static>(
        &self,
        f: impl FnOnce(&mut S, &mut Ctx<S>) -> Result<T, S::Error> + 'static,
    ) -> T {
        let reply = Reply::new();
        let sent = Rc::clone(&reply);
        self.shared
            .requests
            .borrow_mut()
            .push_back(Box::new(move |actor, ctx| {
                sent.set(f(actor, ctx)?);
                Ok(())
            }));
        self.shared.hub.wake();
        poll_fn(|cx| reply.poll(cx)).await
    }

    /// Resolves once `check`, asked after every turn of the actor, returns `Some`. A plain
    /// function of the state, as [`Service::work_for`](super::Service::work_for) is: it runs at
    /// every turn while the task waits.
    pub async fn until<T: 'static>(&self, mut check: impl FnMut(&S) -> Option<T> + 'static) -> T {
        // what the task waits for from here is the actor's state, not a call that is out
        self.hold.release();
        let reply = Reply::new();
        let sent = Rc::clone(&reply);
        self.shared
            .checks
            .borrow_mut()
            .push(Check(Box::new(move |actor| {
                if let Some(value) = check(actor) {
                    sent.set(value);
                    Checked::Resolved
                } else if Rc::strong_count(&sent) == 1 {
                    // the task let go of its wait
                    Checked::Abandoned
                } else {
                    Checked::Waiting
                }
            })));
        self.shared.hub.wake();
        poll_fn(|cx| reply.poll(cx)).await
    }
}

/// Tells the actor's loop that a task can be polled again.
#[derive(Default)]
struct Hub {
    any: AtomicBool,
    outer: Mutex<Option<Waker>>,
}

impl Hub {
    fn wake(&self) {
        self.any.store(true, Ordering::SeqCst);
        if let Some(waker) = &*self.outer.lock().unwrap_or_else(PoisonError::into_inner) {
            waker.wake_by_ref();
        }
    }
}

struct TaskWaker {
    awake: AtomicBool,
    hub: Arc<Hub>,
}

impl Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.awake.store(true, Ordering::SeqCst);
        self.hub.wake();
    }
}

enum State<S: Actor> {
    /// Behind the task before it in its lane.
    Queued(Maker<S>),
    Running(LocalBoxFuture<'static, Finish<S>>),
}

struct Slot<S: Actor> {
    name: &'static str,
    lane: Option<Lane>,
    once: Option<Lane>,
    waker: Arc<TaskWaker>,
    hold: Release,
    state: State<S>,
}

/// The tasks of one run.
pub(super) struct Tasks<S: Actor> {
    slots: Vec<Slot<S>>,
    shared: Rc<Shared<S>>,
    hub: Arc<Hub>,
    /// The tasks that hold a wait for quiet.
    out: Arc<Out>,
    /// Whether a task came or went since the counters last heard of the tasks.
    changed: bool,
}

impl<S: Actor> Default for Tasks<S> {
    fn default() -> Self {
        let hub = Arc::<Hub>::default();
        Self {
            slots: Vec::new(),
            shared: Rc::new(Shared {
                hub: Arc::clone(&hub),
                requests: RefCell::new(VecDeque::new()),
                checks: RefCell::new(Vec::new()),
            }),
            hub,
            out: Arc::default(),
            changed: false,
        }
    }
}

impl<S: Actor> Tasks<S> {
    fn actor_ref(&self, hold: &Rc<Hold>) -> ActorRef<S> {
        ActorRef {
            shared: Rc::clone(&self.shared),
            hold: Rc::clone(hold),
        }
    }

    /// The tasks that haven't yet waited for the actor's state or ended.
    pub(super) fn out(&self) -> Arc<Out> {
        Arc::clone(&self.out)
    }

    /// Whether a task started with `once` is out.
    pub(super) fn has_once(&self, once: &Lane) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.once.as_ref() == Some(once))
    }

    /// Starts the task `maker` makes, or queues it behind the one in its `lane`, replacing the
    /// one that waits there.
    pub(super) fn submit(
        &mut self,
        name: &'static str,
        lane: Option<Lane>,
        once: Option<Lane>,
        maker: Maker<S>,
    ) {
        self.changed = true;
        let waker = Arc::new(TaskWaker {
            awake: AtomicBool::new(false),
            hub: Arc::clone(&self.hub),
        });
        let busy = lane.as_ref().is_some_and(|lane| {
            self.slots
                .iter()
                .any(|slot| slot.lane.as_ref() == Some(lane))
        });
        let hold = Rc::new(Hold {
            out: Arc::clone(&self.out),
            start: Cell::new(Some(self.out.start())),
        });
        let state = if busy {
            self.slots
                .retain(|slot| !(slot.lane == lane && matches!(slot.state, State::Queued(_))));
            State::Queued(maker)
        } else {
            self.start(&waker, &hold, maker)
        };
        let hold = Release(hold);
        self.slots.push(Slot {
            name,
            lane,
            once,
            waker,
            hold,
            state,
        });
    }

    fn start(&self, waker: &Arc<TaskWaker>, hold: &Rc<Hold>, maker: Maker<S>) -> State<S> {
        waker.awake.store(true, Ordering::SeqCst);
        self.hub.any.store(true, Ordering::SeqCst);
        State::Running(maker(self.actor_ref(hold)))
    }

    /// The queued task of `lane` starts, in its place.
    fn next_in(&mut self, lane: &Lane) {
        let Some(position) = self.slots.iter().position(|slot| {
            slot.lane.as_ref() == Some(lane) && matches!(slot.state, State::Queued(_))
        }) else {
            return;
        };
        let Slot {
            name,
            lane,
            once,
            waker,
            hold,
            state,
        } = self.slots.remove(position);
        let State::Queued(maker) = state else {
            return;
        };
        let state = self.start(&waker, &hold.0, maker);
        self.slots.insert(
            position,
            Slot {
                name,
                lane,
                once,
                waker,
                hold,
                state,
            },
        );
    }

    /// Polls each running task that was woken, once; the ends of those that finished, and
    /// whether any was polled.
    fn poll_awake(&mut self) -> (Vec<Finish<S>>, bool) {
        let mut finished = Vec::new();
        let mut polled = false;
        let mut index = 0;
        while let Some(slot) = self.slots.get_mut(index) {
            let State::Running(future) = &mut slot.state else {
                index += 1;
                continue;
            };
            if !slot.waker.awake.swap(false, Ordering::SeqCst) {
                index += 1;
                continue;
            }
            polled = true;
            let waker = Waker::from(Arc::clone(&slot.waker));
            match future.as_mut().poll(&mut Context::from_waker(&waker)) {
                Poll::Pending => index += 1,
                Poll::Ready(finish) => {
                    finished.push(finish);
                    let slot = self.slots.remove(index);
                    self.changed = true;
                    if let Some(lane) = &slot.lane {
                        self.next_in(lane);
                    }
                }
            }
        }
        (finished, polled)
    }

    /// Whether the loop has to turn for a task: one woke, or a `with` waits. Keeps `cx`'s waker
    /// for the next wake.
    pub(super) fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<()> {
        {
            let mut outer = self
                .hub
                .outer
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match &*outer {
                Some(waker) if waker.will_wake(cx.waker()) => {}
                _ => *outer = Some(cx.waker().clone()),
            }
        }
        if self.hub.any.load(Ordering::SeqCst) || !self.shared.requests.borrow().is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Whether every task is parked on the actor: nothing runs and no `with` waits, so only a
    /// change of the actor can move them.
    pub(super) fn is_parked(&self) -> bool {
        !self.hub.any.load(Ordering::SeqCst)
            && self.shared.requests.borrow().is_empty()
            && self
                .slots
                .iter()
                .all(|slot| !slot.waker.awake.load(Ordering::SeqCst))
            && !self.shared.checks.borrow().is_empty()
    }

    /// Tells `counters` which tasks run now, when that changed since it last heard.
    pub(super) fn publish(&mut self, counters: &Counters) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        counters.set_tasks(
            self.slots
                .iter()
                .map(|slot| WorkState {
                    item: match &slot.lane {
                        Some(lane) => format!("task {}[{lane:?}]", slot.name),
                        None => format!("task {}", slot.name),
                    },
                    state: match slot.state {
                        State::Queued(_) => "queued",
                        State::Running(_) => "running",
                    }
                    .to_owned(),
                })
                .collect(),
        );
    }
}

/// The tasks' turn: runs the `with` closures, asks the `until` checks and polls the tasks they
/// woke, again while one moved another, at most [`ROUNDS`] times; the rest waits for the next
/// turn, after the actions that came meanwhile.
///
/// Whether a `with` closure ran: only that changes the actor.
///
/// # Errors
///
/// The error of a `with` closure or of a task's end, which ends the run.
pub(super) fn drive<S: Actor>(actor: &mut S, ctx: &mut Ctx<S>) -> Result<bool, S::Error> {
    let mut with_ran = false;
    if ctx.tasks.is_empty() {
        // a wake after the last task ended must not keep the loop turning
        ctx.tasks.hub.any.store(false, Ordering::SeqCst);
        with_ran = run_requests(actor, ctx)?;
        if ctx.tasks.is_empty() {
            return Ok(with_ran);
        }
    }
    for _ in 0..ROUNDS {
        ctx.tasks.hub.any.store(false, Ordering::SeqCst);
        let ran = run_requests(actor, ctx)?;
        with_ran |= ran;
        let mut moved = ran;
        moved |= ctx.tasks.shared.run_checks(actor);
        let (finished, polled) = ctx.tasks.poll_awake();
        moved |= polled;
        for finish in finished {
            finish(ctx)?;
        }
        if !moved {
            return Ok(with_ran);
        }
    }
    warn!(rounds = ROUNDS, "the tasks didn't settle");
    // the wake of the last `with` outlives the task it was for
    let left = !ctx.tasks.is_empty();
    ctx.tasks.hub.any.store(left, Ordering::SeqCst);
    Ok(with_ran)
}

/// Runs the queued `with` closures; whether any ran.
fn run_requests<S: Actor>(actor: &mut S, ctx: &mut Ctx<S>) -> Result<bool, S::Error> {
    let mut ran = false;
    loop {
        let request = ctx.tasks.shared.requests.borrow_mut().pop_front();
        let Some(request) = request else {
            return Ok(ran);
        };
        request(actor, ctx)?;
        ran = true;
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use super::*;
    use crate::actor::{Service, Surface};
    use crate::{Recover, Recovery};

    #[derive(Debug, thiserror::Error)]
    #[error("broke")]
    struct Broke;

    impl Recover for Broke {
        fn recovery(&self) -> Recovery {
            Recovery::Retry
        }
    }

    #[derive(Default)]
    struct Probe {
        go: bool,
        log: Vec<&'static str>,
    }

    impl Service for Probe {
        const NAME: &'static str = "tasks-probe";
        type Config = ();
        type State = ();
        type Error = Broke;

        fn surface(_: &mut Surface<Self>) {}

        fn start((): &(), _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Broke>> {
            ready(Ok(Self::default()))
        }
    }

    /// A task that ends once `go`, logging `what`.
    fn after_go(ctx: &mut Ctx<Probe>, lane: &'static str, what: &'static str) {
        ctx.task_in(lane, async move |actor: ActorRef<Probe>| {
            actor.until(|probe: &Probe| probe.go.then_some(())).await;
            actor
                .with(move |probe: &mut Probe, _| {
                    probe.log.push(what);
                    Ok(())
                })
                .await;
        });
    }

    #[tokio::test]
    async fn a_task_waits_for_the_state_and_settle_stops_at_the_wait() {
        let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
        after_go(&mut ctx, "a", "done");
        Ctx::settle(&mut probe, &mut ctx).await.unwrap();
        assert!(probe.log.is_empty(), "it waits for `go`");
        probe.go = true;
        Ctx::settle(&mut probe, &mut ctx).await.unwrap();
        assert_eq!(probe.log, ["done"]);
        assert!(ctx.tasks.is_empty());
    }

    #[tokio::test]
    async fn a_lane_runs_one_task_and_a_newer_one_replaces_the_one_that_waits() {
        let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
        after_go(&mut ctx, "a", "first");
        after_go(&mut ctx, "a", "second");
        after_go(&mut ctx, "a", "third");
        after_go(&mut ctx, "b", "other lane");
        probe.go = true;
        Ctx::settle(&mut probe, &mut ctx).await.unwrap();
        assert_eq!(probe.log, ["first", "other lane", "third"]);
    }

    #[tokio::test]
    async fn a_with_that_fails_ends_the_run() {
        let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
        ctx.task(async |actor: ActorRef<Probe>| {
            actor.with(|_: &mut Probe, _| Err::<(), _>(Broke)).await;
        });
        let error = Ctx::settle(&mut probe, &mut ctx).await.unwrap_err();
        assert_eq!(error.to_string(), "broke");
    }

    #[tokio::test]
    async fn a_task_that_returns_an_error_ends_the_run() {
        let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
        ctx.task(async |_: ActorRef<Probe>| Err::<(), _>(Broke));
        assert!(Ctx::settle(&mut probe, &mut ctx).await.is_err());
    }

    #[tokio::test]
    async fn a_task_waiting_on_a_call_is_driven_by_settle() {
        let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
        let (send, receive) = tokio::sync::oneshot::channel::<&'static str>();
        ctx.task(async move |actor: ActorRef<Probe>| {
            let what = receive.await.unwrap_or("closed");
            actor
                .with(move |probe: &mut Probe, _| {
                    probe.log.push(what);
                    Ok(())
                })
                .await;
        });
        let settling = Ctx::settle(&mut probe, &mut ctx);
        let sending = async {
            tokio::task::yield_now().await;
            send.send("heard").unwrap();
        };
        let (settled, ()) = tokio::join!(settling, sending);
        settled.unwrap();
        assert_eq!(probe.log, ["heard"]);
    }

    #[test]
    fn no_task_costs_nothing() {
        let mut ctx = Ctx::<Probe>::detached();
        let mut probe = Probe::default();
        assert!(ctx.tasks.is_empty());
        drive(&mut probe, &mut ctx).unwrap();
        assert!(ctx.tasks.is_empty());
    }

    #[tokio::test]
    async fn a_task_that_ends_in_the_last_round_leaves_the_loop_idle() {
        let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
        ctx.task(async |actor: ActorRef<Probe>| {
            for _ in 0..ROUNDS - 1 {
                actor.with(|_: &mut Probe, _| Ok(())).await;
            }
        });
        drive(&mut probe, &mut ctx).unwrap();
        assert!(ctx.tasks.is_empty());
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(ctx.tasks.poll_ready(&mut cx), Poll::Pending);
    }

    #[tokio::test]
    async fn a_wake_after_the_last_task_ended_leaves_the_loop_idle() {
        let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
        ctx.task(async |_: ActorRef<Probe>| {});
        drive(&mut probe, &mut ctx).unwrap();
        ctx.tasks.hub.wake();
        drive(&mut probe, &mut ctx).unwrap();
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(ctx.tasks.poll_ready(&mut cx), Poll::Pending);
    }

    mod properties {
        use std::task::Waker;

        use proptest::collection::vec;
        use proptest::prelude::*;

        use super::*;

        proptest! {
            /// Tasks of any number of steps, each a `with` or an `until` that holds at once: the loop
            /// is ready only while a task is left, however many turns they take.
            #[test]
            fn the_loop_is_ready_only_while_a_task_is_left(
                tasks in vec(vec(any::<bool>(), 0..20), 0..5),
            ) {
                let (mut probe, mut ctx) = (Probe::default(), Ctx::<Probe>::detached());
                for steps in tasks {
                    ctx.task(async move |actor: ActorRef<Probe>| {
                        for with in steps {
                            if with {
                                actor.with(|_: &mut Probe, _| Ok(())).await;
                            } else {
                                actor.until(|_: &Probe| Some(())).await;
                            }
                        }
                    });
                }
                let mut cx = Context::from_waker(Waker::noop());
                for _ in 0..64 {
                    drive(&mut probe, &mut ctx).unwrap();
                    let ready = ctx.tasks.poll_ready(&mut cx).is_ready();
                    prop_assert_eq!(ready, !ctx.tasks.is_empty());
                    if ctx.tasks.is_empty() {
                        return Ok(());
                    }
                }
                prop_assert!(false, "the tasks never ended");
            }
        }
    }
}
