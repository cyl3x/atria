//! The actor runtime every service runs on.
//!
//! A service is an [`Actor`]: a value that [`start`](Actor::start) makes from its config, typed
//! action handlers ([`Handlers`]), and the long-running work it does now, declared as a function of
//! demand and state ([`Actor::work_for`]). The runtime reconciles that work by name and key after
//! every handler and every demand change, so a service writes no event loop: it says which
//! sources it follows, which timers tick and what it holds, and the runtime starts, updates and
//! stops them. Slow calls go out on tasks of their own ([`Ctx::spawn_in`]), and their results come
//! back as handlers, so a slow peer never holds the actor up.
//!
//! **Threads:** actors run on the services thread's `LocalSet` ([`ServicesThread`](crate::runtime::ServicesThread)), on its one
//! current-thread runtime, so nothing an actor holds has to be `Send`. Handlers run one at a time.
//! The UI thread talks to an actor through its [`Mailbox`](crate::runtime::Mailbox) and reads what it publishes from
//! [`Spawned`](crate::runtime::Spawned); it drives each service's [`Lifecycle`](crate::runtime::Lifecycle).
//!
//! **Failures:** an error says how to recover ([`Recover`]): a work item's
//! [`Recovery::Backoff`](crate::Recovery::Backoff) backs off that item alone; any other error, or a
//! panic in a handler, a source or a work item, ends the run, and the runtime restarts it after a
//! backoff or once the backend is back ([`Actor::wait_for_backend`]), publishing the service's
//! [`Availability`](crate::Availability) on the way.

mod attempt;
mod calls;
mod ctx;
pub(crate) mod events;
pub(crate) mod handlers;
mod lane;
pub(crate) mod lifecycle;
pub(crate) mod mailbox;
mod needs;
mod requests;
mod retry;
mod running;
pub(crate) mod service;
pub(crate) mod services;
pub(crate) mod supervise;
mod tasks;
mod work;

use std::collections::HashMap;
use std::error::Error as StdError;
use std::future::{Future, ready};
use std::hash::Hash;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub use crate::definition::attempt_types::Failure;
pub(crate) use attempt::failed_of;
pub use attempt::{
    Allowed, Attempt, Done, DoneOf, Fail, Failing, HasAttempt, Never, NoAttempt, Reported,
    Reporting, Reports, Unreported,
};
pub use ctx::Ctx;
pub(crate) use handlers::BoxedAction;
pub use handlers::{
    ActionKind, ActionType, Handler, Handlers, Hook, HookWith, KeyedHook, OnceHandler, Outcome,
    ProcessHandler,
};
pub use needs::{Need, Needs, NoNeeds, ViewNeeds};
pub use requests::{Asked, Asker, Incoming, NoAnswer, RequestIds, Requests};
pub use retry::{RetryWhen, WatchError};
pub use service::{Global, Reason, Service, Surface};
pub use tasks::ActorRef;
pub use work::{
    AddedEvery, AddedEveryWith, AddedHeldWith, PollNext, ProcessEvent, Subscriptions, Work,
};

use crate::Recover;
use crate::definition::Failed;

/// A boxed future that may borrow and needn't be `Send`.
pub type LocalBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// A service as an actor: a value that [`start`](Self::start) makes, typed action handlers
/// ([`handlers`](Self::handlers)), and work declared by [`work_for`](Self::work_for).
///
/// The actor lives for one run: an error or a panic drops it, and the next run starts from
/// [`start`](Self::start) again, so every restart begins from fresh state. What outlives a run is
/// the [`Config`](Self::Config), the state last published, and the actions that wait.
///
/// [`Wants`](Self::Wants), [`Query`](Self::Query) and [`Answer`](Self::Answer) are what the windows
/// state and query of the service. The service's Slint surface derives them; until a service has
/// one, any types with the bounds will do (`()` for none).
pub trait Actor: Sized + 'static {
    /// The service's name in logs and `msg stats`.
    const NAME: &'static str;

    /// How many actions may wait for the actor, across its restarts; a full queue drops the
    /// newest action, logged.
    const QUEUE: usize = 16;

    /// How long an action waits for a service that isn't available (a setter, or a command with
    /// an attempt) before it is dropped, and a call with an attempt fails as `unavailable`: ten
    /// seconds cover a start and a quick restart of a daemon.
    const WAIT: Duration = Duration::from_secs(10);

    /// Where the service finds its backends, kept across restarts.
    type Config: Send + 'static;

    /// What the service publishes: [`Default`] until the first run publishes, and the last state
    /// stays while the service is unavailable.
    type State: Clone + PartialEq + Default + Send + Sync + 'static;

    /// What the windows wish for, joined across them.
    type Wants: Clone + PartialEq + Default + Send + Sync + 'static;

    /// A query a binding asks, with its arguments. The answers are a map by it.
    type Query: Clone + Eq + Hash + Send + Sync + 'static;

    /// The answer to a [`Query`](Self::Query).
    type Answer: Clone + PartialEq + Send + Sync + 'static;

    /// The service's error, whose [`Recover`] classification decides what follows a failure.
    type Error: StdError + Recover + 'static;

    /// Registers the action handlers, one per action type ([`Handlers::action`]). The default
    /// registers none.
    fn handlers(_handlers: &mut Handlers<Self>) {}

    /// Connects to the backends and reads the first state into `ctx`. The runtime publishes what
    /// `ctx` holds, starts the work, and marks the service available once both are done.
    ///
    /// Runs on the services thread, as a handler does; it may await, and a stop cuts it short.
    ///
    /// # Errors
    ///
    /// Any failure, classified by its [`Recover`] implementation; a panic is a
    /// [`Recovery::Retry`](crate::Recovery::Retry).
    fn start(
        config: &Self::Config,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Self::Error>>;

    /// The work the service does now, for `demand` and its own state.
    ///
    /// The runtime calls it after the start, after every handler and every demand change, and
    /// again after any start, stop or update of a work item changed the state, until the work
    /// settles (at most 8 times in a row, then a warning). Items are matched by kind, name and
    /// key: a new one starts, a gone one stops, and a kept one takes its new params in place.
    /// Keep it a plain function of its inputs, quick and without side effects, that never reads
    /// the clock: a deadline comes from the state ([`Work`]).
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self>;

    /// [`work_for`](Self::work_for) for the demand as the runtime holds it, which a service that
    /// wraps it ([`Needs`]) shares instead of copying.
    fn work_for_shared(&self, demand: &Arc<DemandOf<Self>>) -> Work<Self> {
        self.work_for(demand)
    }

    /// When a run that ended as unavailable starts again, if
    /// [`wait_for_backend`](Self::wait_for_backend) isn't to say: [`RetryWhen::backoff`], which
    /// leaves it to that.
    fn retry_when(_config: &Self::Config, _cause: &Self::Error) -> RetryWhen {
        RetryWhen::backoff()
    }

    /// Resolves once the backend whose absence ended a run with
    /// [`Recovery::Unavailable`](crate::Recovery::Unavailable) is back: its D-Bus name has an
    /// owner, its socket exists. `cause` is the error that ended the run, so a service with
    /// several backends waits for the one that was missing. The default resolves at once, so a
    /// service that can't watch its backend tries again after a backoff: at once, then after
    /// 500 ms, doubling up to 30 s.
    ///
    /// The runtime restarts the service when it resolves, so it must resolve at once when the
    /// backend is already back: subscribe to the change before checking the current state, or a
    /// return in between is missed.
    ///
    /// # Errors
    ///
    /// When the backend can't be watched. The runtime logs it and restarts the service after a
    /// backoff instead, whatever the error's classification. A panic counts as such an error.
    fn wait_for_backend(
        _config: &Self::Config,
        _cause: &Self::Error,
    ) -> impl Future<Output = Result<(), Self::Error>> {
        ready(Ok(()))
    }
}

/// What the windows want of a service: their joined wishes and the queries their bindings ask.
#[derive(Debug, Clone, PartialEq)]
pub struct Demand<W, A> {
    /// The joined wishes.
    pub wants: W,
    /// The live queries, each once.
    pub queries: Vec<A>,
}

impl<W: Default, A> Default for Demand<W, A> {
    fn default() -> Self {
        Self {
            wants: W::default(),
            queries: Vec::new(),
        }
    }
}

/// [`Demand`] of actor `S`.
pub type DemandOf<S> = Demand<<S as Actor>::Wants, <S as Actor>::Query>;

/// What an actor publishes: its state, and the answers to the live queries. Both are shared, so
/// a snapshot is cheap to clone: a reader clones it and lets go of the watch's borrow before it
/// works with it, since the actor's next publish waits for that borrow.
#[derive(Debug)]
pub struct Snapshot<T, A, R> {
    /// The state.
    pub value: Arc<T>,
    /// The answers, by query; an answer goes once nothing asks its query.
    pub answers: Arc<HashMap<A, R>>,
    /// Why a query that can fail has failed, by query; it goes with its answer.
    pub query_failures: Arc<HashMap<A, Failed>>,
}

impl<T, A, R> Clone for Snapshot<T, A, R> {
    fn clone(&self) -> Self {
        Self {
            value: Arc::clone(&self.value),
            answers: Arc::clone(&self.answers),
            query_failures: Arc::clone(&self.query_failures),
        }
    }
}

impl<T: Default, A, R> Default for Snapshot<T, A, R> {
    fn default() -> Self {
        Self {
            value: Arc::default(),
            answers: Arc::default(),
            query_failures: Arc::default(),
        }
    }
}

impl<T, A, R> std::ops::Deref for Snapshot<T, A, R> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

/// [`Snapshot`] of actor `S`.
pub type SnapshotOf<S> = Snapshot<<S as Actor>::State, <S as Actor>::Query, <S as Actor>::Answer>;

/// The last segment of a type's path, without generic arguments: `Rescan` for
/// `atria_network::Rescan`, a static name for `msg stats`.
fn short_name(type_name: &'static str) -> &'static str {
    let path = type_name.split('<').next().unwrap_or(type_name);
    path.rsplit("::").next().unwrap_or(path)
}

#[cfg(test)]
mod tests;
