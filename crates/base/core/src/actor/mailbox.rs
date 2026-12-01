//! An actor's mailbox: demand on a watch, which the actor reads before every action, and actions
//! in a bounded queue that outlives a restart.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use super::handlers::{ActionType, BoxedAction};
use super::{Actor, DemandOf};
use crate::definition::{Attempts, Shared};

/// Sends actions and demand to an actor, from the UI thread or any other, without waiting. Cheap
/// to clone.
///
/// Demand is a value, not a queue: the actor sees the latest, and sees it before any action sent
/// after it, so an action finds the work its window's wishes call for. Actions wait in a queue of
/// [`Actor::QUEUE`] that outlives a restart, in the order sent, except that an action replaces a
/// waiting one it [replaces](ActionType::replaces); a full queue drops the newest, logged.
pub struct Mailbox<S: Actor> {
    queue: Arc<Queue>,
    demand: watch::Sender<Arc<DemandOf<S>>>,
}

impl<S: Actor> Clone for Mailbox<S> {
    fn clone(&self) -> Self {
        Self {
            queue: Arc::clone(&self.queue),
            demand: self.demand.clone(),
        }
    }
}

impl<S: Actor> fmt::Debug for Mailbox<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mailbox")
            .field("actor", &S::NAME)
            .finish_non_exhaustive()
    }
}

impl<S: Actor> Mailbox<S> {
    pub(super) fn new(queue: Arc<Queue>, demand: watch::Sender<Arc<DemandOf<S>>>) -> Self {
        Self { queue, demand }
    }

    /// Sends `action`. Dropped, logged, when the queue is full, when the service is gone, or while
    /// it is unavailable for an action that doesn't wait ([`ActionType::WAITS`]).
    pub fn act<A: ActionType>(&self, action: A) {
        self.send(BoxedAction::new(action));
    }

    /// Sends an action made already, as [`act`](Self::act) does.
    pub fn send(&self, action: BoxedAction) {
        self.queue.push(action);
    }

    /// Sets what the windows want, their wishes and their queries together, so the actor never
    /// sees the wishes of one demand with the queries of another; an equal demand wakes nobody.
    pub fn demand(&self, demand: DemandOf<S>) {
        self.demand.send_if_modified(|current| {
            if **current == demand {
                return false;
            }
            *current = Arc::new(demand);
            true
        });
    }

    /// The demand the actor sees now: for a test of what a global sends.
    pub fn demanded(&self) -> Arc<DemandOf<S>> {
        Arc::clone(&self.demand.borrow())
    }

    /// Resolves once the actor has handled everything sent before and everything else that was
    /// ready (call results, timers, sources), and waits for more: for a test that checks what
    /// didn't happen, such as an event, without a fixed sleep. It waits while the service isn't
    /// running, and resolves once it is gone.
    pub fn settled(&self) -> impl Future<Output = ()> + use<S> {
        let idle = self.queue.wait_idle(Wait::Idle);
        async move {
            // a sender dropped with the queue says the actor is gone
            idle.await.unwrap_or_default();
        }
    }

    /// Like [`settled`](Self::settled), and also waits while a call, a blocking job or a task is
    /// out that the service started after the latest action was sent: resolves once the actor has
    /// handled what was sent and that work has ended. A task is out until it ends or first waits
    /// for the actor's state with `until`. What ran before, such as a call that lasts as long
    /// as a connection, isn't waited for. For a caller that holds something while a service
    /// finishes an action, such as a capture that saves a file.
    pub fn quiet(&self) -> impl Future<Output = ()> + use<S> {
        let idle = self.queue.wait_idle(Wait::Quiet);
        async move {
            idle.await.unwrap_or_default();
        }
    }
}

/// What a wait for the actor's idle needs besides the idle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// The actor looks and finds nothing to handle.
    Idle,
    /// The same, and no call or blocking job the service started after the latest action was
    /// sent is out.
    Quiet,
}

/// The actions that wait for one actor, shared by its mailboxes and its runs.
pub(super) struct Queue {
    actor: &'static str,
    capacity: usize,
    /// How long an action waits for an unavailable service.
    wait: Duration,
    /// Where the calls of the actions it refuses or drops end.
    attempts: Arc<Attempts>,
    state: Mutex<State>,
    /// Whether a [`Mailbox::settled`] waits, read at every idle without the lock.
    settling: AtomicBool,
    /// How many times the actor began to look for something to handle.
    looks: AtomicU64,
}

struct State {
    actions: VecDeque<BoxedAction>,
    /// The actor's task, while it waits for an action.
    waker: Option<Waker>,
    /// Whether the service is available: an action that drops while it isn't is dropped.
    available: bool,
    /// The actor is gone for good.
    closed: bool,
    /// What waits for the actor to be idle, each with the look it came after (a look that began
    /// before it may have missed what was sent with it) and, for a quiet, the start it ignores
    /// work before.
    settled: Vec<(u64, Wait, u64, oneshot::Sender<()>)>,
    /// The number of the latest start when the latest action was sent: what started after it
    /// belongs to that action or later.
    pushed_at: u64,
}

impl Queue {
    pub(super) fn new(
        actor: &'static str,
        capacity: usize,
        wait: Duration,
        attempts: Arc<Attempts>,
    ) -> Self {
        Self {
            actor,
            capacity,
            wait,
            attempts,
            state: Mutex::new(State {
                actions: VecDeque::new(),
                waker: None,
                available: false,
                closed: false,
                settled: Vec::new(),
                pushed_at: 0,
            }),
            settling: AtomicBool::new(false),
            looks: AtomicU64::new(0),
        }
    }

    /// Ends the attempt of `action`, which the queue didn't keep.
    fn refuse(&self, action: &BoxedAction, shared: Shared, detail: &str) {
        if let Some(call) = &action.call {
            self.attempts.refuse(call, shared, detail);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn push(&self, mut action: BoxedAction) {
        let waker = {
            let mut state = self.lock();
            if state.closed {
                debug!(actor = self.actor, ?action, "the service is gone, dropped");
                self.refuse(&action, Shared::Unavailable, "the service stopped");
                return;
            }
            if !state.available {
                if !action.waits {
                    debug!(actor = self.actor, ?action, "not available, dropped");
                    self.refuse(&action, Shared::Unavailable, "the service isn't available");
                    return;
                }
                action.deadline = Some(Instant::now() + self.wait);
            }
            let now = Instant::now();
            state.actions.retain(|waiting| {
                let live = waiting.deadline.is_none_or(|deadline| deadline > now);
                if !live {
                    self.refuse(
                        waiting,
                        Shared::Unavailable,
                        "the service did not come back",
                    );
                }
                live
            });
            if let Some(replaced) = state
                .actions
                .iter()
                .position(|waiting| action.replaces(waiting))
            {
                state.actions.remove(replaced);
            }
            if state.actions.len() >= self.capacity {
                warn!(actor = self.actor, ?action, "the queue is full, dropped");
                self.refuse(&action, Shared::Failed, "the service's queue is full");
                return;
            }
            state.actions.push_back(action);
            state.pushed_at = crate::metrics::starts();
            state.waker.take()
        };
        // woken outside the lock: the actor takes it at once on the services thread
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// The next action, or `Pending` with `cx`'s waker kept until one comes.
    pub(super) fn poll_next(&self, cx: &mut Context<'_>) -> Poll<BoxedAction> {
        let mut state = self.lock();
        let now = Instant::now();
        while let Some(action) = state.actions.pop_front() {
            if action.deadline.is_some_and(|deadline| deadline <= now) {
                debug!(actor = self.actor, ?action, "waited too long, dropped");
                self.refuse(
                    &action,
                    Shared::Unavailable,
                    "the service did not come back",
                );
                continue;
            }
            return Poll::Ready(action);
        }
        match &mut state.waker {
            Some(waker) if waker.will_wake(cx.waker()) => {}
            waker => *waker = Some(cx.waker().clone()),
        }
        Poll::Pending
    }

    /// A wait that the actor's next idle ends; the actor is woken, so an idle one finds it.
    fn wait_idle(&self, wait: Wait) -> oneshot::Receiver<()> {
        let (settled, idle) = oneshot::channel();
        let waker = {
            let mut state = self.lock();
            if state.closed {
                return idle;
            }
            let after = self.looks.load(Ordering::SeqCst);
            let since = state.pushed_at;
            state.settled.push((after, wait, since, settled));
            self.settling.store(true, Ordering::SeqCst);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        idle
    }

    /// The actor begins to look for something to handle: the look's number, for
    /// [`idle`](Self::idle).
    pub(super) fn look(&self) -> u64 {
        self.looks.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The actor's look `look` found nothing to handle, and it waits, with calls or jobs out or
    /// not: what waited for that before the look began is told, a wait for quiet only when
    /// `work_out` finds none out that started after the wait's start.
    pub(super) fn idle(&self, look: u64, work_out: impl Fn(u64) -> bool) {
        if !self.settling.load(Ordering::SeqCst) {
            return;
        }
        let told: Vec<_> = {
            let mut state = self.lock();
            let (told, kept) = std::mem::take(&mut state.settled).into_iter().partition(
                |(after, wait, since, _)| {
                    *after < look && (*wait == Wait::Idle || !work_out(*since))
                },
            );
            state.settled = kept;
            self.settling
                .store(!state.settled.is_empty(), Ordering::SeqCst);
            told
        };
        for (_, _, _, settled) in told {
            settled.send(()).unwrap_or_default();
        }
    }

    /// Whether the service is available now, for the actions that drop while it isn't.
    pub(super) fn set_available(&self, available: bool) {
        self.lock().available = available;
    }

    /// Drops the waiting actions that must not reach a restarted service, after a run failed: the
    /// commands. A setter stays, and its bound starts now.
    pub(super) fn drop_stale(&self) {
        let deadline = Instant::now() + self.wait;
        let mut state = self.lock();
        state.actions.retain(|action| {
            if !action.waits {
                self.refuse(action, Shared::Unavailable, "the service restarted");
            }
            action.waits
        });
        for action in &mut state.actions {
            action.deadline.get_or_insert(deadline);
        }
    }

    /// The actor is gone: the waiting actions go, and later ones are dropped.
    pub(super) fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.available = false;
        for action in state.actions.drain(..) {
            self.refuse(&action, Shared::Unavailable, "the service stopped");
        }
        state.waker = None;
        state.settled.clear();
    }
}
