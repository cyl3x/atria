//! What a handler gets besides the actor: [`Ctx`], with publishing, answers, and calls that run on
//! tasks of their own.

use std::any::{TypeId, type_name};
use std::borrow::Borrow;
use std::collections::HashSet;
use std::fmt;
use std::future::poll_fn;
use std::hash::Hash;
use std::panic::resume_unwind;
use std::sync::{Arc, PoisonError};

use tokio::sync::watch;
use tracing::{debug, warn};

use super::attempt::{Attempt, Outbox, failed_of};
use super::calls::Calls;
use super::events::{BoxedEvent, EventQueue};
use super::handlers::{OnceHandler, Outcome};
use super::lane::Lane;
use super::tasks::{ActorRef, Finish, Maker, Tasks, drive};
use super::{Actor, DemandOf, LocalBoxFuture, Needs, SnapshotOf, short_name};
use crate::definition::{
    AttemptKey, Attempts, Call, Callback, Ended, Event, Failed, Failure, FailureReason, View,
};
use crate::metrics::{Counters, metered};

/// What a call's result does once it is back: runs its handler on the actor.
type Run<S> = Box<
    dyn for<'a> FnOnce(
            &'a mut S,
            &'a mut Ctx<S>,
        ) -> LocalBoxFuture<'a, Result<(), <S as Actor>::Error>>
        + Send,
>;

/// A call's handler, with the name `msg stats` counts it under.
pub(super) struct Done<S: Actor> {
    pub(super) name: &'static str,
    pub(super) run: Run<S>,
}

/// What calls are ordered by: their lane, or nothing (each its own).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum CallKey {
    Once(u64),
    For(Lane),
}

/// What a handler gets besides the actor: publishing, answers, and calls that run on tasks of
/// their own. Services thread only; a test makes one with [`detached`](Self::detached).
pub struct Ctx<S: Actor> {
    snapshot: SnapshotOf<S>,
    /// What the windows needed last: the demand last seen, which the handlers read.
    needs: Needs<S>,
    /// The queries of `demand`: an answer to another one is dropped. `None` while detached
    /// without a demand, which takes every answer.
    asked: Option<HashSet<S::Query>>,
    dirty: bool,
    publisher: Option<watch::Sender<SnapshotOf<S>>>,
    /// What the handlers emitted since the last flush.
    emitted: Vec<BoxedEvent>,
    events: Option<Arc<EventQueue>>,
    pub(super) calls: Calls<CallKey, Option<Done<S>>>,
    next_call: u64,
    /// The flows that wait for the actor's state, polled in the actor's turn.
    pub(super) tasks: Tasks<S>,
    /// The events the service's surface declares: `None` without a surface, which checks nothing.
    declared: Option<Arc<HashSet<TypeId>>>,
    /// The undeclared events already warned of.
    warned: HashSet<TypeId>,
    counters: Option<Arc<Counters>>,
    /// The handler that runs now, which names the handlers of its calls that have no name.
    pub(super) current: &'static str,
    attempts: Arc<Attempts>,
    /// The start of the service this context belongs to.
    epoch: u64,
    /// The call of the action that runs now, until its handler ends it or takes it as pending.
    pub(super) call: Option<Call>,
    /// Whether the handler that runs now took its call with [`pending`](Self::pending).
    pending_taken: bool,
    /// Why the run ends once the item that said so returned (a closed channel).
    ended: Option<String>,
    /// What attempts ended since the last flush: shown once the state is published.
    outbox: Outbox,
}

impl<S: Actor> fmt::Debug for Ctx<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ctx")
            .field("actor", &S::NAME)
            .finish_non_exhaustive()
    }
}

impl<S: Actor> Ctx<S> {
    /// The context of a run, which publishes into `publisher` and counts its calls in
    /// `counters`, starting from what was published last.
    pub(super) fn running(
        publisher: watch::Sender<SnapshotOf<S>>,
        events: Arc<EventQueue>,
        counters: Arc<Counters>,
        attempts: Arc<Attempts>,
        epoch: u64,
    ) -> Self {
        let snapshot = publisher.borrow().clone();
        Self {
            snapshot,
            needs: Needs::default(),
            asked: None,
            dirty: false,
            publisher: Some(publisher),
            emitted: Vec::new(),
            events: Some(events),
            calls: Calls::default(),
            next_call: 0,
            tasks: Tasks::default(),
            declared: None,
            warned: HashSet::new(),
            counters: Some(counters),
            current: S::NAME,
            attempts,
            epoch,
            call: None,
            pending_taken: false,
            ended: None,
            outbox: Outbox::default(),
        }
    }

    /// Takes the events the service's surface declares, which [`emit`](Self::emit) checks against.
    pub(super) fn declare_events(&mut self, events: Option<Arc<HashSet<TypeId>>>) {
        self.declared = events;
    }

    /// A context that publishes nowhere, for a test that calls a handler as a plain method and
    /// looks at [`published`](Self::published), `answer_of` and [`emitted`](Self::emitted). Its
    /// calls run on the current tokio runtime; [`settle`](Self::settle) runs their handlers.
    #[must_use]
    pub fn detached() -> Self {
        Self {
            snapshot: SnapshotOf::<S>::default(),
            needs: Needs::default(),
            asked: None,
            dirty: false,
            publisher: None,
            emitted: Vec::new(),
            events: None,
            calls: Calls::default(),
            next_call: 0,
            tasks: Tasks::default(),
            declared: None,
            warned: HashSet::new(),
            counters: None,
            current: S::NAME,
            attempts: Attempts::new(S::WAIT, Arc::new(|| {})),
            epoch: 0,
            call: None,
            pending_taken: false,
            ended: None,
            outbox: Outbox::default(),
        }
    }

    /// The attempt of the action that runs now, to end later: with [`Attempt::done`],
    /// [`Attempt::fail`] or [`Attempt::end`] from a call's result, or from the actor's state.
    /// Without it the attempt ends `done` when the handler returns, or as the handler's
    /// [`Done`](super::Done) says. Inert for an action without an attempt. A handler takes it
    /// once: a second call in the same handler (a helper that takes it after the handler did)
    /// would be inert too and fail the attempt, so a debug build panics at it. `R` is the reason
    /// it fails with, inferred from where it is kept.
    pub fn attempt<R>(&mut self) -> Attempt<R> {
        debug_assert!(
            !(self.pending_taken && self.call.is_none()),
            "a handler takes `ctx.attempt()` once: a second one is inert and fails the attempt"
        );

        self.pending_taken |= self.call.is_some();
        Attempt::new(
            self.call.take(),
            Arc::clone(&self.attempts),
            Arc::clone(&self.outbox),
        )
    }

    /// The attempt of the action that runs now, for a call or a task that ends it: inert for an
    /// action without one, and for the second call or task of one action.
    fn carry<R>(&mut self) -> Attempt<R> {
        self.pending_taken |= self.call.is_some();
        Attempt::new(
            self.call.take(),
            Arc::clone(&self.attempts),
            Arc::clone(&self.outbox),
        )
    }

    /// Begins the attempt of `action` of the global `V`, for an attempt the service began itself
    /// (NetworkManager activating on its own): its key and what it wants are those a window's
    /// call of `action` gives. It is recorded only while a window watches the attempt or one is
    /// in flight: `None` otherwise, and the service then records nothing. `A` must have an
    /// attempt or report through another's (`reports = …`), which a build checks.
    pub fn begin_attempt<V: View, A: Callback, R>(&mut self, action: &A) -> Option<Attempt<R>> {
        const {
            assert!(
                A::ATTEMPT.is_some() || A::FEEDS.is_some(),
                "the action has no attempt to begin"
            );
        }
        let (name, target) = match (A::ATTEMPT, A::FEEDS) {
            (Some(decl), _) => (A::NAME, decl.target),
            (None, Some(feed)) => (feed.action, feed.target),
            (None, None) => return None,
        };
        let values = action.to_values();
        let key = AttemptKey::of(V::GLOBAL, name, &values, target);
        let wanted = self.attempts.wanted(&values, target);
        let call = self.attempts.begin_own(&key, wanted, self.epoch())?;
        Some(Attempt::new(
            Some(call),
            Arc::clone(&self.attempts),
            Arc::clone(&self.outbox),
        ))
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Ends the run once the item that runs returned, as a transient failure: the service starts
    /// again after a backoff.
    pub(super) fn end_run(&mut self, why: String) {
        self.ended = Some(why);
    }

    /// Why the run ends, once something said so.
    pub(super) fn take_ended(&mut self) -> Option<String> {
        self.ended.take()
    }

    /// Fails the attempt of the action that runs now.
    pub(super) fn fail_current<R: FailureReason>(&mut self, failure: Failure<R>) {
        if let Some(call) = self.call.take() {
            self.end(call, Ended::Failed(failed_of(failure)));
        }
    }

    /// The action that runs now has returned: its attempt worked, unless it was taken as pending
    /// or failed.
    pub(super) fn end_current(&mut self) {
        self.pending_taken = false;
        if let Some(call) = self.call.take() {
            self.end(call, Ended::Done);
        }
    }

    fn end(&self, call: Call, ended: Ended) {
        self.outbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((call, ended));
    }

    /// Publishes `state` once the handler has returned, without copying it; a state equal to the
    /// one published wakes nobody.
    pub fn publish(&mut self, state: S::State) {
        self.snapshot.value = Arc::new(state);
        self.dirty = true;
    }

    /// Changes the state in place with `change` and publishes it once the handler has returned,
    /// so an actor keeps no copy of its own. The state is copied once while the windows still
    /// hold the one published, at the first change after a publish; a state that ends equal to
    /// the one published wakes nobody.
    pub fn update(&mut self, change: impl FnOnce(&mut S::State)) {
        change(Arc::make_mut(&mut self.snapshot.value));
        self.dirty = true;
    }

    /// What [`needs`](Self::needs) holds, for the services not yet moved over.
    #[doc(hidden)]
    pub fn demand(&self) -> &DemandOf<S> {
        &self.needs.demand
    }

    /// What the windows need now, joined over every counting window.
    ///
    /// As of the last reconcile, which is before each handler's turn; in `start`, as of the run's
    /// start. A handler reads a placed element's parameters here (`ctx.needs().placed::<A>()`)
    /// instead of keeping a copy.
    pub fn needs(&self) -> &Needs<S> {
        &self.needs
    }

    /// Takes `needs` as what the windows need, for a test that calls a handler as a plain method
    /// on a [`detached`](Self::detached) context: [`needs`](Self::needs) reads it, and answers to
    /// queries it doesn't ask are dropped from then on.
    pub fn set_needs(&mut self, needs: &Needs<S>) {
        self.track(&needs.demand);
    }

    /// Takes `demand` as what the windows want, for a test that calls a handler as a plain method
    /// on a [`detached`](Self::detached) context: [`demand`](Self::demand) reads it, and answers
    /// to queries it doesn't ask are dropped from then on.
    pub fn set_demand(&mut self, demand: DemandOf<S>) {
        self.track(&Arc::new(demand));
    }

    /// Answers `ask` with `answer`, published with the state and kept until no binding asks it
    /// any more; an equal answer wakes nobody, and an answer to a query no binding asks is
    /// dropped. A service answers through the typed `answer`; this is for the runtime's tests
    /// of actors without a definition.
    #[cfg(test)]
    pub(crate) fn answer_any(&mut self, ask: &S::Query, answer: S::Answer) {
        self.answer_by(ask, answer, || ask.clone());
    }

    /// [`answer_any`](Self::answer_any) by a borrowed form of the ask, which `ask` makes into one only
    /// for a new answer.
    pub(crate) fn answer_by<K>(
        &mut self,
        key: &K,
        answer: S::Answer,
        ask: impl FnOnce() -> S::Query,
    ) where
        K: Hash + Eq + ?Sized,
        S::Query: Borrow<K>,
    {
        if let Some(asked) = &self.asked
            && !asked.contains(key)
        {
            debug!("an answer to a query no binding asks, dropped");
            return;
        }
        // an answer ends a failure, also the answer that is already held
        if self.snapshot.query_failures.contains_key(key) {
            Arc::make_mut(&mut self.snapshot.query_failures).remove(key);
            self.dirty = true;
        }
        if self
            .snapshot
            .answers
            .get(key)
            .is_some_and(|held| *held == answer)
        {
            return;
        }
        let answers = Arc::make_mut(&mut self.snapshot.answers);
        match answers.get_mut(key) {
            Some(held) => *held = answer,
            None => {
                answers.insert(ask(), answer);
            }
        }
        self.dirty = true;
    }

    /// [`failure_of`](Self::failure_of) by a borrowed form of the ask.
    pub(crate) fn failed_by<K>(&self, key: &K) -> Option<&Failed>
    where
        K: Hash + Eq + ?Sized,
        S::Query: Borrow<K>,
    {
        self.snapshot.query_failures.get(key)
    }

    /// Records that the query `key` fails with `failed`, published with the state and kept until
    /// no binding asks it any more or it is answered; the last answer stays. A failure of a query
    /// no binding asks is dropped.
    pub(crate) fn fail_by<K>(&mut self, key: &K, failed: Failed, ask: impl FnOnce() -> S::Query)
    where
        K: Hash + Eq + ?Sized,
        S::Query: Borrow<K>,
    {
        if let Some(asked) = &self.asked
            && !asked.contains(key)
        {
            debug!("a failure of a query no binding asks, dropped");
            return;
        }
        let failures = Arc::make_mut(&mut self.snapshot.query_failures);
        match failures.get_mut(key) {
            Some(held) if *held == failed => return,
            Some(held) => *held = failed,
            None => {
                failures.insert(ask(), failed);
            }
        }
        self.dirty = true;
    }

    /// [`answered_any`](Self::answered_any) by a borrowed form of the ask.
    pub(crate) fn answered_by<K>(&self, key: &K) -> Option<&S::Answer>
    where
        K: Hash + Eq + ?Sized,
        S::Query: Borrow<K>,
    {
        self.snapshot.answers.get(key)
    }

    /// Emits `event` to the windows once the handler has returned, after the state it published:
    /// a window's handler of it sees the state that caused it.
    ///
    /// An event no global of the service declares reaches no window: it is logged once, and a debug
    /// build asserts.
    pub fn emit<E: Event>(&mut self, event: E) {
        if let Some(declared) = &self.declared
            && !declared.contains(&TypeId::of::<E>())
            && self.warned.insert(TypeId::of::<E>())
        {
            warn!(
                event = E::NAME,
                "emitted an event no global declares, dropped"
            );
            debug_assert!(
                false,
                "`{}` is emitted but no global declares it: add `.event::<…>()` to the surface",
                E::NAME
            );
        }
        self.emitted.push(Box::new(event));
    }

    /// The events of type `E` emitted and not yet sent: for a test that calls a handler as a
    /// plain method.
    pub fn emitted<E: Event>(&self) -> impl Iterator<Item = &E> {
        self.emitted.iter().filter_map(|event| event.downcast_ref())
    }

    /// The state published last, by this run or the one before it.
    pub fn published(&self) -> &S::State {
        &self.snapshot.value
    }

    /// The answer to `ask`; `None` while it has none.
    #[cfg(test)]
    pub(crate) fn answered_any(&self, ask: &S::Query) -> Option<&S::Answer> {
        self.snapshot.answers.get(ask)
    }

    /// Starts `call` beside the actor and hands its result to `on_done`, a [`OnceHandler`], once it
    /// ends.
    ///
    /// `call` runs on the services thread's one current-thread runtime, apart from the actor's
    /// turn: awaiting a slow peer holds nothing up, but blocking code in it stalls every service
    /// (use [`spawn_blocking`](Self::spawn_blocking)). `on_done` runs on the actor, in its own
    /// turn. Calls of the same run end with it. A call that panics fails the run like a handler
    /// that panics: the runtime restarts it from fresh state.
    ///
    /// `on_done` counts in `msg stats` under its name when it is a function, under the handler that
    /// made the call when it is a closure.
    ///
    /// A call made by the handler of an action with an attempt carries it when `on_done` reports it
    /// (`Done<…>`): the attempt ends with the result, after the state `on_done` published.
    pub fn spawn<T, H, M>(&mut self, call: impl Future<Output = T> + Send + 'static, on_done: H)
    where
        T: Send + 'static,
        H: OnceHandler<S, T, M> + Send,
        M: 'static,
    {
        let key = self.once();
        let name = self.name_of::<H>();
        let attempt = self.carried::<T, H, M>();
        self.submit(key, then(call, name, attempt, on_done));
    }

    /// Like [`spawn`](Self::spawn), ordered by `lane`, any hashable value: one call per lane runs
    /// at a time, and a newer call replaces the one that waits, so a lane ends at the last value
    /// asked. Calls in different lanes run at once.
    pub fn spawn_in<L, T, H, M>(
        &mut self,
        lane: L,
        call: impl Future<Output = T> + Send + 'static,
        on_done: H,
    ) where
        L: Hash + Eq + fmt::Debug + 'static,
        T: Send + 'static,
        H: OnceHandler<S, T, M> + Send,
        M: 'static,
    {
        let name = self.name_of::<H>();
        let attempt = self.carried::<T, H, M>();
        self.submit(
            CallKey::For(Lane::of(lane)),
            then(call, name, attempt, on_done),
        );
    }

    /// Starts `call` as [`spawn`](Self::spawn) does, for a call whose end needs no handler.
    pub fn detach(&mut self, call: impl Future<Output = ()> + Send + 'static) {
        let key = self.once();
        self.submit(key, async move {
            call.await;
            None
        });
    }

    /// Like [`spawn_in`](Self::spawn_in), for a call whose end needs no handler.
    pub fn detach_in<L: Hash + Eq + fmt::Debug + 'static>(
        &mut self,
        lane: L,
        call: impl Future<Output = ()> + Send + 'static,
    ) {
        self.submit(CallKey::For(Lane::of(lane)), async move {
            call.await;
            None
        });
    }

    /// Starts the flow `flow`, a local future that reaches the actor through its [`ActorRef`].
    ///
    /// `flow` is polled inside the actor's turn, on the services thread's one current-thread
    /// runtime: blocking code in it stalls every service, and what waits for the actor's state
    /// (`until`, `with`) resumes at the end of a turn. What it returns is what a handler returns:
    /// nothing, a `Result` whose error ends the run, or `Done<…>`, which ends the attempt of the
    /// action that started it. A task ends with the run; `msg stats` lists it under the handler
    /// that started it, or under the service's name when a `with` did.
    pub fn task<O, F>(&mut self, flow: F)
    where
        O: Outcome<S::Error>,
        F: AsyncFnOnce(ActorRef<S>) -> O + 'static,
    {
        self.start_task(None, None, flow);
    }

    /// Like [`task`](Self::task), ordered by `lane`, with the same thread and blocking rules: one
    /// task per lane runs at a time, and a newer one replaces the one that waits (an attempt it
    /// carries fails).
    pub fn task_in<L, O, F>(&mut self, lane: L, flow: F)
    where
        L: Hash + Eq + fmt::Debug + 'static,
        O: Outcome<S::Error>,
        F: AsyncFnOnce(ActorRef<S>) -> O + 'static,
    {
        self.start_task(Some(Lane::of(lane)), None, flow);
    }

    /// Like [`task`](Self::task), with the same thread and blocking rules, unless a task started
    /// with `key` still runs or waits: then `flow` is dropped unrun, and the attempt of the action
    /// that runs now stays with it.
    pub fn task_once<K, O, F>(&mut self, key: K, flow: F)
    where
        K: Hash + Eq + fmt::Debug + 'static,
        O: Outcome<S::Error>,
        F: AsyncFnOnce(ActorRef<S>) -> O + 'static,
    {
        let key = Lane::of(key);
        if !self.tasks.has_once(&key) {
            self.start_task(None, Some(key), flow);
        }
    }

    /// Whether a task started with `key` by [`task_once`](Self::task_once) still runs or waits.
    pub fn has_task<K: Hash + Eq + fmt::Debug + 'static>(&self, key: K) -> bool {
        self.tasks.has_once(&Lane::of(key))
    }

    fn start_task<O, F>(&mut self, lane: Option<Lane>, once: Option<Lane>, flow: F)
    where
        O: Outcome<S::Error>,
        F: AsyncFnOnce(ActorRef<S>) -> O + 'static,
    {
        let attempt = O::REPORTS.then(|| self.carry::<O::Reason>());
        let maker: Maker<S> = Box::new(move |actor| {
            Box::pin(async move {
                let output = flow(actor).await;
                Box::new(move |ctx: &mut Ctx<S>| ctx.end_task(attempt, output)) as Finish<S>
            })
        });
        self.tasks.submit(self.current, lane, once, maker);
    }

    /// A task's end: what it returned says what became of the attempt it carried.
    fn end_task<O: Outcome<S::Error>>(
        &mut self,
        attempt: Option<Attempt<O::Reason>>,
        output: O,
    ) -> Result<(), S::Error> {
        self.call = attempt.and_then(Attempt::into_call);
        let outcome = output.finish(self);
        if outcome.is_ok() {
            self.end_current();
        }
        outcome
    }

    fn carried<T, H, M>(&mut self) -> Option<Attempt<<H as OnceHandler<S, T, M>>::Reason>>
    where
        H: OnceHandler<S, T, M>,
    {
        <H as OnceHandler<S, T, M>>::REPORTS.then(|| self.carry())
    }

    /// Runs `job` on the blocking pool, counted for the service in `msg stats`
    /// ([`spawn_blocking`](crate::spawn_blocking)), and hands its result to `on_done` on the
    /// actor. A job that panics fails the run like a handler that panics.
    pub fn spawn_blocking<T, H, M>(&mut self, job: impl FnOnce() -> T + Send + 'static, on_done: H)
    where
        T: Send + 'static,
        H: OnceHandler<S, T, M> + Send,
        M: 'static,
    {
        let job = crate::spawn_blocking(job);
        let key = self.once();
        let name = self.name_of::<H>();
        let attempt = self.carried::<T, H, M>();
        self.submit(key, async move {
            match job.await {
                Ok(result) => Some(done(name, result, attempt, on_done)),
                // the call's task panics with the job's payload, which fails the run
                Err(join_error) => match join_error.try_into_panic() {
                    Ok(payload) => resume_unwind(payload),
                    Err(join_error) => {
                        warn!(error = %join_error, "a blocking job was cancelled");
                        None
                    }
                },
            }
        });
    }

    /// Waits for every call that is out and runs the handlers of their results, and drives the
    /// tasks, until no call is out and every task has ended or waits only for the actor's state
    /// (an [`until`](ActorRef::until) no state has met yet): for a test that drives a handler and
    /// its calls and tasks by hand.
    ///
    /// # Errors
    ///
    /// The first error a call's handler or a task returns; the calls still out stay out.
    pub async fn settle(actor: &mut S, ctx: &mut Self) -> Result<(), S::Error> {
        loop {
            drive(actor, ctx)?;
            let calls_out = ctx.calls.is_out();
            let tasks_go = !ctx.tasks.is_empty() && !ctx.tasks.is_parked();
            if !calls_out && !tasks_go {
                return Ok(());
            }
            tokio::select! {
                next = ctx.calls.next(), if calls_out => {
                    let Some((_, done)) = next else { continue };
                    // a call that panicked panics the test, as the runtime restarts the run for it
                    let done = done.unwrap_or_else(|payload| resume_unwind(payload));
                    if let Some(done) = done {
                        (done.run)(actor, ctx).await?;
                        ctx.end_current();
                    }
                }
                () = poll_fn(|cx| ctx.tasks.poll_ready(cx)), if tasks_go => {}
            }
        }
    }

    fn once(&mut self) -> CallKey {
        self.next_call = self.next_call.wrapping_add(1);
        CallKey::Once(self.next_call)
    }

    fn name_of<H>(&self) -> &'static str {
        let name = type_name::<H>();
        if name.contains("{{closure}}") {
            self.current
        } else {
            short_name(name)
        }
    }

    fn submit(
        &mut self,
        key: CallKey,
        call: impl Future<Output = Option<Done<S>>> + Send + 'static,
    ) {
        match &self.counters {
            // the call's polls and blocking jobs count for the service
            Some(counters) => self.calls.submit(key, metered(Arc::clone(counters), call)),
            None => self.calls.submit(key, call),
        }
    }

    /// Takes the queries of `demand` as the ones asked, and drops the answers to the others: once
    /// per demand, not per event.
    pub(super) fn track(&mut self, demand: &Arc<DemandOf<S>>) {
        if self.asked.is_some() && Arc::ptr_eq(&self.needs.demand, demand) {
            return;
        }
        let queries: HashSet<S::Query> = demand.queries.iter().cloned().collect();
        if self
            .snapshot
            .answers
            .keys()
            .any(|ask| !queries.contains(ask))
        {
            Arc::make_mut(&mut self.snapshot.answers).retain(|ask, _| queries.contains(ask));
            self.dirty = true;
        }
        if self
            .snapshot
            .query_failures
            .keys()
            .any(|ask| !queries.contains(ask))
        {
            Arc::make_mut(&mut self.snapshot.query_failures).retain(|ask, _| queries.contains(ask));
            self.dirty = true;
        }
        self.needs = Needs::new(Arc::clone(demand));
        self.asked = Some(queries);
    }

    /// Publishes the snapshot if a handler changed it, then sends the events emitted with it.
    pub(super) fn flush(&mut self, demand: &watch::Receiver<Arc<DemandOf<S>>>) {
        self.publish_changes(demand);
        if let Some(counters) = &self.counters {
            self.tasks.publish(counters);
        }
        // an attempt shows `done` after the state that caused it
        let ended =
            std::mem::take(&mut *self.outbox.lock().unwrap_or_else(PoisonError::into_inner));
        for (call, ended) in ended {
            self.attempts.resolve(&call, ended);
        }
        if let Some(events) = &self.events
            && !self.emitted.is_empty()
        {
            events.send(self.emitted.drain(..));
        }
    }

    /// Publishes a new state unless it equals the one published, which the snapshot then shares
    /// again. The answers are kept for the latest demand first, so an answer to a query that just
    /// left is never published.
    fn publish_changes(&mut self, demand: &watch::Receiver<Arc<DemandOf<S>>>) {
        let latest = Arc::clone(&*demand.borrow());
        self.track(&latest);
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let Some(publisher) = &self.publisher else {
            return;
        };
        // a copy of the two pointers: the comparisons run outside the watch's lock
        let sent = publisher.borrow().clone();
        let same_value =
            Arc::ptr_eq(&sent.value, &self.snapshot.value) || *sent.value == *self.snapshot.value;
        if same_value {
            self.snapshot.value = sent.value;
        }
        let same_answers = Arc::ptr_eq(&sent.answers, &self.snapshot.answers)
            || *sent.answers == *self.snapshot.answers;
        if same_answers {
            self.snapshot.answers = sent.answers;
        }
        let same_query_failures = Arc::ptr_eq(&sent.query_failures, &self.snapshot.query_failures)
            || *sent.query_failures == *self.snapshot.query_failures;
        if same_query_failures {
            self.snapshot.query_failures = sent.query_failures;
        }
        if !(same_value && same_answers && same_query_failures) {
            publisher.send_replace(self.snapshot.clone());
        }
    }
}

async fn then<S: Actor, T, H, M>(
    call: impl Future<Output = T> + Send + 'static,
    name: &'static str,
    attempt: Option<Attempt<<H as OnceHandler<S, T, M>>::Reason>>,
    on_done: H,
) -> Option<Done<S>>
where
    T: Send + 'static,
    H: OnceHandler<S, T, M> + Send,
    M: 'static,
{
    let result = call.await;
    Some(done(name, result, attempt, on_done))
}

fn done<S: Actor, T, H, M>(
    name: &'static str,
    result: T,
    attempt: Option<Attempt<<H as OnceHandler<S, T, M>>::Reason>>,
    on_done: H,
) -> Done<S>
where
    T: Send + 'static,
    H: OnceHandler<S, T, M> + Send,
    M: 'static,
{
    Done {
        name,
        run: Box::new(move |actor: &mut S, ctx: &mut Ctx<S>| {
            // the result's end is the action's, when the handler reports it
            ctx.call = attempt.and_then(Attempt::into_call);
            Box::pin(async move { on_done.call(actor, result, ctx).await })
                as LocalBoxFuture<'_, Result<(), S::Error>>
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::future::{Future, ready};

    use super::*;
    use crate::actor::{Service, Surface};
    use crate::definition::{Argument, Declarations, Value};

    #[derive(Debug, thiserror::Error)]
    #[error("never")]
    struct Never;

    impl crate::Recover for Never {
        fn recovery(&self) -> crate::Recovery {
            crate::Recovery::Retry
        }
    }

    struct Probe;

    impl Service for Probe {
        const NAME: &'static str = "emit-probe";
        type Config = ();
        type State = ();
        type Error = Never;

        fn surface(_: &mut Surface<Self>) {}

        fn start((): &(), _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Never>> {
            ready(Ok(Self))
        }
    }

    struct Heard;

    impl Event for Heard {
        const NAME: &'static str = "heard";
        const DOC: &'static str = "";

        fn arguments(_: &mut Vec<Argument>, _: &mut Declarations) {}

        fn to_values(&self) -> Vec<Value> {
            Vec::new()
        }
    }

    #[test]
    fn a_declared_event_is_emitted() {
        let mut ctx = Ctx::<Probe>::detached();
        ctx.declare_events(Some(Arc::new(HashSet::from([TypeId::of::<Heard>()]))));
        ctx.emit(Heard);
        assert_eq!(ctx.emitted::<Heard>().count(), 1);
    }

    #[test]
    fn a_context_without_a_surface_checks_nothing() {
        let mut ctx = Ctx::<Probe>::detached();
        ctx.emit(Heard);
        assert_eq!(ctx.emitted::<Heard>().count(), 1);
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "no global declares it")]
    fn an_undeclared_event_asserts_in_a_debug_build() {
        let mut ctx = Ctx::<Probe>::detached();
        ctx.declare_events(Some(Arc::new(HashSet::new())));
        ctx.emit(Heard);
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn an_undeclared_event_is_warned_of_once() {
        let mut ctx = Ctx::<Probe>::detached();
        ctx.declare_events(Some(Arc::new(HashSet::new())));
        ctx.emit(Heard);
        ctx.emit(Heard);
        assert_eq!(ctx.warned.len(), 1);
    }
}
