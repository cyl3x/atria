//! The events an actor emits ([`Ctx::emit`](super::Ctx::emit)), on their way to the windows:
//! [`Events`], a bounded queue that drops its oldest event when full.

use std::any::Any;
use std::collections::VecDeque;
use std::fmt;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use tracing::warn;

/// How many events wait for the windows before the oldest is dropped.
pub(super) const EVENTS: usize = 64;

/// An event, erased: [`Definition::event`](crate::definition::Definition::event) converts it.
pub type BoxedEvent = Box<dyn Any + Send>;

/// The events an actor emitted, each sent after the state published with it, so a receiver that
/// shows the latest snapshot before it delivers an event shows the state that caused it. Any
/// thread; one receiver.
pub struct Events {
    queue: Arc<EventQueue>,
}

impl fmt::Debug for Events {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Events")
            .field("actor", &self.queue.actor)
            .finish_non_exhaustive()
    }
}

impl Events {
    pub(super) fn new(queue: Arc<EventQueue>) -> Self {
        Self { queue }
    }

    /// The next event, or `Pending` with `cx`'s waker kept until one comes; `None` once the
    /// actor is gone and every event is taken.
    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<BoxedEvent>> {
        let mut state = self.queue.lock();
        if let Some(event) = state.events.pop_front() {
            return Poll::Ready(Some(event));
        }
        if state.closed {
            return Poll::Ready(None);
        }
        match &mut state.waker {
            Some(waker) if waker.will_wake(cx.waker()) => {}
            waker => *waker = Some(cx.waker().clone()),
        }
        Poll::Pending
    }

    /// The next event; `None` once the actor is gone and every event is taken.
    pub async fn next(&mut self) -> Option<BoxedEvent> {
        poll_fn(|cx| self.poll_next(cx)).await
    }

    /// The next event if one waits, without waiting: for a test that checks, once the actor has
    /// [settled](crate::runtime::Mailbox::settled), that a change emitted nothing.
    pub fn try_next(&mut self) -> Option<BoxedEvent> {
        self.queue.lock().events.pop_front()
    }
}

/// The queue between an actor and its [`Events`], which outlives the actor's runs.
pub(super) struct EventQueue {
    actor: &'static str,
    capacity: usize,
    state: Mutex<State>,
}

struct State {
    events: VecDeque<BoxedEvent>,
    waker: Option<Waker>,
    closed: bool,
}

impl EventQueue {
    pub(super) fn new(actor: &'static str, capacity: usize) -> Self {
        Self {
            actor,
            capacity,
            state: Mutex::new(State {
                events: VecDeque::new(),
                waker: None,
                closed: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `events`, in order; a full queue drops its oldest, logged, since a window that
    /// keeps up wants the newest.
    pub(super) fn send(&self, events: impl IntoIterator<Item = BoxedEvent>) {
        let waker = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            for event in events {
                if state.events.len() >= self.capacity && state.events.pop_front().is_some() {
                    warn!(
                        actor = self.actor,
                        "the windows fall behind its events, the oldest dropped"
                    );
                }
                state.events.push_back(event);
            }
            state.waker.take()
        };
        // woken outside the lock: the receiver takes it at once
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// The actor is gone: the receiver takes what waits, then ends.
    pub(super) fn close(&self) {
        let waker = {
            let mut state = self.lock();
            state.closed = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}
