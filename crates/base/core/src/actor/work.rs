//! Declared work: what [`Service::work`](super::Service::work) returns. Each item has a kind, a static name, a key and
//! params; the runtime ([`Running`](super::running::Running)) matches items by kind, name and key,
//! starts new ones, stops gone ones, and hands a kept one its new params in place.

use std::any::Any;
use std::fmt::{self, Debug};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use futures_core::Stream;
use tokio::process::ChildStdin;
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinSet};
use tokio::time::{Instant, sleep_until};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::handlers::{Handler, Hook, HookWith, ProcessHandler};
use super::{Actor, Ctx, LocalBoxFuture};
use crate::wall_sleep::wait_wall;
use crate::{Aligned, Followed, Process, ProcessError, error_chain, wait_for_due};

/// Items that run while declared, matched by kind, name and key.
///
/// Every item has a static name, which logs and `msg stats` use; keyed kinds have a key. Declaring
/// one item twice keeps the later declaration's params, at the first one's place. Handlers are
/// functions of the actor, never capturing closures: what an item needs is in its key and params,
/// or in the actor. `work` builds it from the needs and the actor's fields alone and never reads
/// the clock: a deadline comes from a field.
pub struct Work<S: Actor> {
    pub(super) items: Vec<Box<dyn Item<S>>>,
}

impl<S: Actor> Default for Work<S> {
    fn default() -> Self {
        Self { items: Vec::new() }
    }
}

impl<S: Actor> Debug for Work<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.described()).finish()
    }
}

/// A source of items that keeps its waker in itself, as `poll_recv` and `poll_join_next` do:
/// what [`Work::events`] follows.
///
/// `Ready(None)` says nothing is there: an empty [`JoinSet`], which waits until a handler changes
/// the actor, after which the runtime polls it again. For a channel or a [`Streamed`] stream it
/// says the source has ended ([`CLOSED_ENDS`](Self::CLOSED_ENDS)).
pub trait PollNext {
    /// What it yields.
    type Item;

    /// Whether `Ready(None)` ends the run (as [`Recovery::Retry`](crate::Recovery::Retry), with a
    /// warning): the source has ended (a channel whose senders are gone, a [`Streamed`] stream
    /// that finished), so nothing will ever come.
    const CLOSED_ENDS: bool = false;

    /// The next item, or `Pending` with `cx`'s waker kept in `self` until one comes.
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>>;
}

impl<T> PollNext for mpsc::Receiver<T> {
    type Item = T;
    const CLOSED_ENDS: bool = true;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        self.poll_recv(cx)
    }
}

impl<T> PollNext for mpsc::UnboundedReceiver<T> {
    type Item = T;
    const CLOSED_ENDS: bool = true;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        self.poll_recv(cx)
    }
}

impl<T: 'static> PollNext for JoinSet<T> {
    type Item = Result<T, JoinError>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_join_next(cx)
    }
}

/// `None` waits, with no waker kept: the actor polls it again after its next turn, so only a field
/// that the actor's own turns fill may be one.
impl<C: PollNext> PollNext for Option<C> {
    type Item = C::Item;
    const CLOSED_ENDS: bool = C::CLOSED_ENDS;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self {
            Some(source) => source.poll_next(cx),
            None => Poll::Pending,
        }
    }
}

/// A [`futures_core::Stream`] of a type the crate can't implement [`PollNext`] on, such as zbus's
/// `SignalStream<'static>`, as a field: `signals: Streamed<SignalStream<'static>>`. A stream type
/// of the crate's own implements [`PollNext`] itself.
///
/// Its end is final and ends the run, as a channel's does; a set that empties and refills is a
/// [`JoinSet`].
#[derive(Debug)]
pub struct Streamed<S>(pub S);

impl<S: Stream + Unpin> PollNext for Streamed<S> {
    type Item = S::Item;
    const CLOSED_ENDS: bool = true;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
        Stream::poll_next(Pin::new(&mut self.0), cx)
    }
}

/// What a followed process says, to the handler of [`Work::process`].
#[derive(Debug)]
pub enum ProcessEvent {
    /// It started; its stdin when it was built with [`Process::keep_stdin`].
    Started(Option<ChildStdin>),
    /// A line of its stdout, as [`Followed::next_line`] reads it.
    Line(String),
    /// It couldn't start, ended, or couldn't be read. The item then waits until it leaves the
    /// work, unless the handler returns a [`Recovery::Backoff`](crate::Recovery::Backoff) error,
    /// which starts the process again after a backoff.
    Ended(ProcessError),
}

impl<S: Actor> Work<S> {
    /// No work.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Each item as `name`, `name[key](…)` or `name(at)`, an item declared twice once, as the
    /// runtime takes it: for table tests of [`Actor::work_for`].
    pub fn described(&self) -> Vec<String> {
        let mut kept: Vec<&dyn Item<S>> = Vec::new();
        for item in &self.items {
            match kept.iter_mut().find(|known| known.same(&**item)) {
                Some(known) => *known = &**item,
                None => kept.push(&**item),
            }
        }
        kept.iter().map(|item| item.describe()).collect()
    }

    /// Adds `item`, at the end; the runtime keeps one of an item declared twice, so declaring
    /// costs no search.
    fn push(&mut self, item: Box<dyn Item<S>>) -> usize {
        self.items.push(item);
        self.items.len() - 1
    }

    /// Something that yields items, polled through `poll`: `handler` takes each.
    ///
    /// It is for a poll over more than one field, such as the first ready one of many watches.
    ///
    /// **The waker lives in the source.** `poll` is called anew at every wake and must keep
    /// `cx`'s waker in the actor's state, as `poll_recv` or `FileWatch::poll_event` do. A future made and dropped inside `poll` (`Notify::notified`,
    /// `watch::Receiver::changed`, a `Sleep`) takes its waker with it: such a source is
    /// unsupported, as its items then wait until something else wakes the actor. A timer is
    /// [`every`](Self::every) or [`at`](Self::at), and a field that is a [`PollNext`] is
    /// [`events`](Self::events).
    pub fn poll<T: 'static, H, M>(
        &mut self,
        name: &'static str,
        poll: fn(&mut S, &mut Context<'_>) -> Poll<T>,
        handler: H,
    ) -> &mut Self
    where
        H: Handler<S, T, M>,
        M: 'static,
    {
        self.push(Box::new(Source {
            name,
            poll: move |actor: &mut S, cx: &mut Context<'_>| poll(actor, cx).map(Next::Item),
            handler,
            ready: None,
            marker: PhantomData,
        }));
        self
    }

    /// Follows the [`PollNext`] that `field` finds in the actor: `handler` takes each item.
    ///
    /// A channel from another thread, a [`JoinSet`], a [`FileWatch`](crate::FileWatch), a
    /// [`Streamed`] stream or an `Option` of one. `handler` runs on the actor when an item comes.
    /// A source that has ended ([`PollNext::CLOSED_ENDS`]) ends the run, which starts again after
    /// a backoff.
    pub fn events<C, H, M>(
        &mut self,
        name: &'static str,
        field: fn(&mut S) -> &mut C,
        handler: H,
    ) -> &mut Self
    where
        C: PollNext + 'static,
        C::Item: 'static,
        H: Handler<S, C::Item, M>,
        M: 'static,
    {
        // nothing there waits: the source is polled again after the next handler
        let poll = move |actor: &mut S, cx: &mut Context<'_>| match field(actor).poll_next(cx) {
            Poll::Ready(Some(item)) => Poll::Ready(Next::Item(item)),
            Poll::Ready(None) if C::CLOSED_ENDS => Poll::Ready(Next::Closed),
            Poll::Ready(None) | Poll::Pending => Poll::Pending,
        };
        self.push(Box::new(Source {
            name,
            poll,
            handler,
            ready: None,
            marker: PhantomData,
        }));
        self
    }

    /// A timer at every multiple of `period` on the wall clock ([`Aligned`]), the first tick at
    /// once. A new period takes effect in place.
    pub fn every<H, M>(
        &mut self,
        name: &'static str,
        period: Duration,
        handler: H,
    ) -> AddedEvery<'_, S>
    where
        H: Hook<S, M>,
        M: 'static,
    {
        let index = self.every_item(name, (), period, (), Bare::new(handler));
        AddedEvery { work: self, index }
    }

    /// Like [`every`](Self::every), handed `params`.
    ///
    /// New params take effect in place, at the next tick, without a restart: one item whose
    /// params are a set serves many targets with one read.
    pub fn every_with<P, H, M>(
        &mut self,
        name: &'static str,
        period: Duration,
        params: P,
        handler: H,
    ) -> AddedEvery<'_, S>
    where
        P: PartialEq + Debug + 'static,
        H: HookWith<S, P, M>,
        M: 'static,
    {
        let index = self.every_item(name, (), period, params, Keyed::new(handler));
        AddedEvery { work: self, index }
    }

    /// Like [`every`](Self::every), one per `key`, handed the key.
    ///
    /// A new key is a new item, which ticks at once.
    pub fn every_for<K, H, M>(
        &mut self,
        name: &'static str,
        key: K,
        period: Duration,
        handler: H,
    ) -> AddedEveryWith<'_, S, K>
    where
        K: Clone + PartialEq + Debug + 'static,
        H: HookWith<S, K, M>,
        M: 'static,
    {
        let index = self.every_item(name, key.clone(), period, key, Keyed::new(handler));
        AddedEveryWith {
            work: self,
            index,
            key: PhantomData,
        }
    }

    fn every_item<K, P, H>(
        &mut self,
        name: &'static str,
        key: K,
        period: Duration,
        params: P,
        handler: H,
    ) -> usize
    where
        K: PartialEq + Debug + 'static,
        P: PartialEq + Debug + 'static,
        H: Tick<S, P>,
    {
        self.push(Box::new(Every {
            name,
            key,
            period,
            params,
            timer: Aligned::immediate(period),
            waiting: None,
            handler,
            stop: None,
        }))
    }

    /// A timer at `deadline`, none without one; a new deadline moves it in place, and one that
    /// fired waits for a new deadline.
    pub fn at<H, M>(
        &mut self,
        name: &'static str,
        deadline: Option<Instant>,
        handler: H,
    ) -> &mut Self
    where
        H: Hook<S, M>,
        M: 'static,
    {
        if let Some(deadline) = deadline {
            self.push_at(name, Deadline::Monotonic(deadline), Bare::new(handler));
        }
        self
    }

    /// Like [`at`](Self::at), at a wall-clock `deadline`: a suspend doesn't stretch the wait, and
    /// the timer fires on the first wake that finds the deadline passed. For an end that is a date,
    /// such as a lease's.
    pub fn at_wall<H, M>(
        &mut self,
        name: &'static str,
        deadline: Option<SystemTime>,
        handler: H,
    ) -> &mut Self
    where
        H: Hook<S, M>,
        M: 'static,
    {
        if let Some(deadline) = deadline {
            self.push_at(name, Deadline::Wall(deadline), Bare::new(handler));
        }
        self
    }

    fn push_at<H: StartHook<S, (), ()>>(
        &mut self,
        name: &'static str,
        deadline: Deadline,
        handler: H,
    ) {
        self.push(Box::new(At {
            name,
            deadline,
            sleep: None,
            fired: false,
            handler,
        }));
    }

    /// Something held while the item is in the work: `start` takes it, `stop` lets it go. Every
    /// start that began gets its stop, at whatever end: the item leaving the work, a start cut
    /// short, a failure or panic of the run, or the service stopping (within its grace). An error
    /// of a stop is logged.
    ///
    /// The hooks run on the actor, as handlers do: while one awaits, no action, item or call
    /// result is handled. A start or stop that waits for a slow peer sends its call with
    /// [`Ctx::spawn_in`] instead and takes the result as a handler.
    pub fn hold<St, Sp, M1, M2>(&mut self, name: &'static str, start: St, stop: Sp) -> &mut Self
    where
        St: Hook<S, M1>,
        Sp: Hook<S, M2>,
        M1: 'static,
        M2: 'static,
    {
        self.push(Box::new(Held {
            name,
            key: (),
            params: (),
            start: Bare::new(start),
            stop: Bare::new(stop),
            in_place: false,
            started: false,
            update_due: false,
        }));
        self
    }

    /// Like [`hold`](Self::hold), handed `params`.
    ///
    /// New params run `start` again on the actor, in place and without a stop, so a start has to
    /// take what it holds already: a gamma ramp that follows a slider at its rate. A
    /// [`Recovery::Backoff`](crate::Recovery::Backoff) error backs off the item, which then starts
    /// again (stop, start) with the params of then.
    pub fn hold_with<P, St, Sp, M1, M2>(
        &mut self,
        name: &'static str,
        params: P,
        start: St,
        stop: Sp,
    ) -> &mut Self
    where
        P: PartialEq + Debug + 'static,
        St: HookWith<S, P, M1>,
        Sp: Hook<S, M2>,
        M1: 'static,
        M2: 'static,
    {
        self.push(Box::new(Held {
            name,
            key: (),
            params,
            start: OfParams::new(start),
            stop: Bare::new(stop),
            in_place: true,
            started: false,
            update_due: false,
        }));
        self
    }

    /// Like [`hold`](Self::hold), one per `key`, handed to both hooks.
    ///
    /// A new key is a new item: the old one stops before the new one starts.
    pub fn hold_for<K, St, Sp, M1, M2>(
        &mut self,
        name: &'static str,
        key: K,
        start: St,
        stop: Sp,
    ) -> &mut Self
    where
        K: PartialEq + Debug + 'static,
        St: HookWith<S, K, M1>,
        Sp: HookWith<S, K, M2>,
        M1: 'static,
        M2: 'static,
    {
        self.push(Box::new(Held {
            name,
            key,
            params: (),
            start: OfKey::new(start),
            stop: Keyed::new(stop),
            in_place: false,
            started: false,
            update_due: false,
        }));
        self
    }

    /// A followed process, one per `key`: started with the item, its stdout's lines handed to
    /// `handler` ([`ProcessEvent`]), and stopped when the item leaves the work or the run ends, by
    /// [`Followed::stop`] on a task of its own (pipes closed, then its group killed after
    /// [`STOP_PATIENCE`](crate::STOP_PATIENCE)), so the actor doesn't wait for it. The process of
    /// a key is the one it started with: a new command is a new key.
    pub fn process<K, H, M>(
        &mut self,
        name: &'static str,
        key: K,
        process: Process,
        handler: H,
    ) -> &mut Self
    where
        K: PartialEq + Debug + 'static,
        H: ProcessHandler<S, K, M>,
        M: 'static,
    {
        self.push(Box::new(Child {
            name,
            key,
            process,
            handler,
            state: Following::Idle,
            ready: None,
            marker: PhantomData,
        }));
        self
    }

    fn set_hook(&mut self, index: usize, hook: Box<dyn Any>) {
        if let Some(item) = self.items.get_mut(index) {
            item.set_hook(hook);
        }
    }
}

impl<S: Actor> Work<S> {
    /// The name [`poll`](Self::poll) had, for the services not yet moved over.
    #[doc(hidden)]
    pub fn source<T: 'static, H, M>(
        &mut self,
        name: &'static str,
        poll: fn(&mut S, &mut Context<'_>) -> Poll<T>,
        handler: H,
    ) -> &mut Self
    where
        H: Handler<S, T, M>,
        M: 'static,
    {
        self.poll(name, poll, handler)
    }

    /// The name [`events`](Self::events) had, for the services not yet moved over.
    #[doc(hidden)]
    pub fn stream<C, H, M>(
        &mut self,
        name: &'static str,
        field: fn(&mut S) -> &mut C,
        handler: H,
    ) -> &mut Self
    where
        C: PollNext + 'static,
        C::Item: 'static,
        H: Handler<S, C::Item, M>,
        M: 'static,
    {
        self.events(name, field, handler)
    }

    /// The name [`hold`](Self::hold) had, for the services not yet moved over.
    #[doc(hidden)]
    pub fn held<St, Sp, M1, M2>(&mut self, name: &'static str, start: St, stop: Sp) -> &mut Self
    where
        St: Hook<S, M1>,
        Sp: Hook<S, M2>,
        M1: 'static,
        M2: 'static,
    {
        self.hold(name, start, stop)
    }
}

/// The [`every`](Work::every) item just added: [`on_stop`](Self::on_stop) adds a hook, or the
/// [`Work`] goes on through it.
pub struct AddedEvery<'a, S: Actor> {
    work: &'a mut Work<S>,
    index: usize,
}

impl<S: Actor> AddedEvery<'_, S> {
    /// Runs `stop` when the item leaves the work or the run ends, such as to drop a sample that
    /// would go stale.
    pub fn on_stop<Sp, M>(self, stop: Sp)
    where
        Sp: Hook<S, M>,
        M: 'static,
    {
        let hook: Box<dyn StopHook<S, ()>> = Box::new(Bare::new(stop));
        self.work.set_hook(self.index, Box::new(hook));
    }
}

/// The [`every_for`](Work::every_for) item just added: [`on_stop`](Self::on_stop) adds a hook,
/// or the [`Work`] goes on through it.
pub struct AddedEveryWith<'a, S: Actor, K> {
    work: &'a mut Work<S>,
    index: usize,
    key: PhantomData<fn(K)>,
}

impl<S: Actor, K: 'static> AddedEveryWith<'_, S, K> {
    /// Runs `stop` with the key when the item leaves the work or the run ends, such as to drop
    /// a sample that would go stale.
    pub fn on_stop<Sp, M>(self, stop: Sp)
    where
        Sp: HookWith<S, K, M>,
        M: 'static,
    {
        let hook: Box<dyn StopHook<S, K>> = Box::new(Keyed::new(stop));
        self.work.set_hook(self.index, Box::new(hook));
    }
}

macro_rules! goes_on {
    ($($added:ident[$($param:ident),*]),*) => {$(
        impl<S: Actor, $($param),*> Deref for $added<'_, S, $($param),*> {
            type Target = Work<S>;

            fn deref(&self) -> &Work<S> {
                self.work
            }
        }

        impl<S: Actor, $($param),*> DerefMut for $added<'_, S, $($param),*> {
            fn deref_mut(&mut self) -> &mut Work<S> {
                self.work
            }
        }

        impl<S: Actor, $($param),*> Debug for $added<'_, S, $($param),*> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                Debug::fmt(&*self.work, f)
            }
        }
    )*};
}

goes_on!(AddedEvery[], AddedEveryWith[K]);

/// What a due item does: run its handler, or start again after its backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Due {
    Fire,
    Start,
}

/// What taking new params did to an item.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Updated {
    /// The item's description differs, so the published work does.
    pub(super) changed: bool,
    /// Its update hook is due.
    pub(super) due: bool,
}

/// One item of [`Work`], erased.
pub(super) trait Item<S: Actor>: Any {
    fn name(&self) -> &'static str;

    fn describe(&self) -> String;

    /// Whether `other` is this item: the same kind, name and key.
    fn same(&self, other: &dyn Item<S>) -> bool;

    /// Whether `newer`, the same item, takes a restart instead of an update in place.
    fn restarts_for(&self, _newer: &dyn Item<S>) -> bool {
        false
    }

    /// Takes `newer`'s params, which is the same item.
    fn update(&mut self, newer: Box<dyn Item<S>>) -> Updated;

    /// Whether the item is due; `cx`'s waker is kept by what it waits for.
    fn poll_ready(&mut self, actor: &mut S, cx: &mut Context<'_>) -> Poll<()>;

    /// Runs the handler of what made it due.
    fn fire<'a>(
        &'a mut self,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>>;

    /// Starts the item: its start handler, if it has one.
    fn start<'a>(
        &'a mut self,
        _actor: &'a mut S,
        _ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, Result<(), S::Error>>> {
        None
    }

    /// Its update hook with the params it took, if it has one and it is due.
    fn apply<'a>(
        &'a mut self,
        _actor: &'a mut S,
        _ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, Result<(), S::Error>>> {
        None
    }

    /// Whether it has ended and starts again after a backoff, rather than waiting for more.
    fn ended(&self) -> bool {
        false
    }

    /// Whether its stop runs a hook, which takes a share of the grace at the end of a run.
    fn stops(&self) -> bool {
        false
    }

    /// Stops the item: its stop handler, if it has one that is due.
    fn stop<'a>(
        self: Box<Self>,
        _actor: &'a mut S,
        _ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, ()>> {
        None
    }

    /// Takes a hook that its builder added.
    fn set_hook(&mut self, _hook: Box<dyn Any>) {}
}

fn same_as<S: Actor, T: Item<S>>(
    item: &T,
    other: &dyn Item<S>,
    key_eq: impl Fn(&T) -> bool,
) -> bool {
    let other: &dyn Any = other;
    other
        .downcast_ref::<T>()
        .is_some_and(|other| other.name() == item.name() && key_eq(other))
}

fn downcast<S: Actor, T: Item<S>>(newer: Box<dyn Item<S>>) -> Option<Box<T>> {
    let newer: Box<dyn Any> = newer;
    newer.downcast().ok()
}

fn hook<T: ?Sized + 'static>(hook: Box<dyn Any>) -> Option<Box<T>> {
    hook.downcast::<Box<T>>().ok().map(|boxed| *boxed)
}

/// What a source's poll found.
enum Next<T> {
    Item(T),
    /// A channel whose senders are all gone.
    Closed,
}

struct Source<T, P, H, M> {
    name: &'static str,
    poll: P,
    handler: H,
    ready: Option<Next<T>>,
    marker: PhantomData<fn() -> M>,
}

impl<S: Actor, T: 'static, P, H, M> Item<S> for Source<T, P, H, M>
where
    P: Fn(&mut S, &mut Context<'_>) -> Poll<Next<T>> + 'static,
    H: Handler<S, T, M>,
    M: 'static,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn describe(&self) -> String {
        self.name.to_owned()
    }

    fn same(&self, other: &dyn Item<S>) -> bool {
        same_as(self, other, |_| true)
    }

    fn update(&mut self, _newer: Box<dyn Item<S>>) -> Updated {
        Updated::default()
    }

    fn poll_ready(&mut self, actor: &mut S, cx: &mut Context<'_>) -> Poll<()> {
        if self.ready.is_none() {
            let item = std::task::ready!((self.poll)(actor, cx));
            self.ready = Some(item);
        }
        Poll::Ready(())
    }

    fn fire<'a>(
        &'a mut self,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        match self.ready.take() {
            Some(Next::Item(item)) => self.handler.call(actor, item, ctx),
            Some(Next::Closed) => {
                warn!(item = self.name, "the source ended, so the run ends");
                ctx.end_run(format!("`{}` ended, so nothing more can come", self.name));
                Box::pin(async { Ok(()) })
            }
            None => Box::pin(async { Ok(()) }),
        }
    }
}

/// A timer's handler, with params or without.
trait Tick<S: Actor, P>: 'static {
    fn tick<'a>(
        &'a self,
        actor: &'a mut S,
        params: &'a P,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>>;
}

/// A hook that gets the item's key: a stop.
trait StopHook<S: Actor, K>: 'static {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        key: &'a K,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>>;
}

/// A hook that gets the item's key and params: a start or an update.
trait StartHook<S: Actor, K, P>: 'static {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        key: &'a K,
        params: &'a P,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>>;
}

/// A handler that takes neither key nor params.
struct Bare<H, M>(H, PhantomData<fn() -> M>);

/// A handler that takes the params, or the key.
struct Keyed<H, M>(H, PhantomData<fn() -> M>);

/// A start that takes the params.
struct OfParams<H, M>(H, PhantomData<fn() -> M>);

/// A start that takes the key.
struct OfKey<H, M>(H, PhantomData<fn() -> M>);

impl<H, M> Bare<H, M> {
    fn new(handler: H) -> Self {
        Self(handler, PhantomData)
    }
}

impl<H, M> Keyed<H, M> {
    fn new(handler: H) -> Self {
        Self(handler, PhantomData)
    }
}

impl<H, M> OfParams<H, M> {
    fn new(handler: H) -> Self {
        Self(handler, PhantomData)
    }
}

impl<H, M> OfKey<H, M> {
    fn new(handler: H) -> Self {
        Self(handler, PhantomData)
    }
}

impl<S: Actor, P: 'static, H: Hook<S, M>, M: 'static> Tick<S, P> for Bare<H, M> {
    fn tick<'a>(
        &'a self,
        actor: &'a mut S,
        _params: &'a P,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.0.call(actor, ctx)
    }
}

impl<S: Actor, P: 'static, H: HookWith<S, P, M>, M: 'static> Tick<S, P> for Keyed<H, M> {
    fn tick<'a>(
        &'a self,
        actor: &'a mut S,
        params: &'a P,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.0.call(actor, params, ctx)
    }
}

impl<S: Actor, H: Hook<S, M>, M: 'static> StopHook<S, ()> for Bare<H, M> {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        _key: &'a (),
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.0.call(actor, ctx)
    }
}

impl<S: Actor, K: 'static, H: HookWith<S, K, M>, M: 'static> StopHook<S, K> for Keyed<H, M> {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        key: &'a K,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.0.call(actor, key, ctx)
    }
}

impl<S: Actor, H: Hook<S, M>, M: 'static> StartHook<S, (), ()> for Bare<H, M> {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        _key: &'a (),
        _params: &'a (),
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.0.call(actor, ctx)
    }
}

impl<S: Actor, P: 'static, H: HookWith<S, P, M>, M: 'static> StartHook<S, (), P>
    for OfParams<H, M>
{
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        _key: &'a (),
        params: &'a P,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.0.call(actor, params, ctx)
    }
}

impl<S: Actor, K: 'static, H: HookWith<S, K, M>, M: 'static> StartHook<S, K, ()> for OfKey<H, M> {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        key: &'a K,
        _params: &'a (),
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.0.call(actor, key, ctx)
    }
}

/// Runs a stop hook, logging its error: at a stop, nothing else is left to do with it.
async fn stopping<S: Actor, K: 'static>(
    name: &'static str,
    stop: &dyn StopHook<S, K>,
    actor: &mut S,
    key: &K,
    ctx: &mut Ctx<S>,
) {
    if let Err(error) = stop.call(actor, key, ctx).await {
        warn!(item = name, error = error_chain(&error), "a stop failed");
    }
}

struct Every<S: Actor, K, P, H> {
    name: &'static str,
    key: K,
    period: Duration,
    params: P,
    timer: Aligned,
    /// The wait for the next tick, kept across polls: it holds the timer's waker.
    waiting: Option<LocalBoxFuture<'static, ()>>,
    handler: H,
    stop: Option<Box<dyn StopHook<S, K>>>,
}

impl<S: Actor, K, P, H> Item<S> for Every<S, K, P, H>
where
    K: PartialEq + Debug + 'static,
    P: PartialEq + Debug + 'static,
    H: Tick<S, P>,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn describe(&self) -> String {
        format!(
            "{}[{:?}]({:?}, {:?})",
            self.name, self.key, self.period, self.params
        )
    }

    fn same(&self, other: &dyn Item<S>) -> bool {
        same_as(self, other, |other| other.key == self.key)
    }

    fn update(&mut self, newer: Box<dyn Item<S>>) -> Updated {
        let Some(newer) = downcast::<S, Self>(newer) else {
            return Updated::default();
        };
        let mut changed = false;
        if newer.period != self.period {
            self.period = newer.period;
            self.timer = Aligned::new(newer.period);
            self.waiting = None;
            changed = true;
        }
        if newer.params != self.params {
            self.params = newer.params;
            changed = true;
        }
        Updated {
            changed,
            due: false,
        }
    }

    fn poll_ready(&mut self, _actor: &mut S, cx: &mut Context<'_>) -> Poll<()> {
        let timer = self.timer.clone();
        let waiting = self
            .waiting
            .get_or_insert_with(|| Box::pin(async move { wait_for_due([&timer]).await }));
        if waiting.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.waiting = None;
        // a wall clock that jumped may leave nothing due: then the next wait sees that
        if self.timer.take_due() {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }

    fn fire<'a>(
        &'a mut self,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.handler.tick(actor, &self.params, ctx)
    }

    fn stop<'a>(
        self: Box<Self>,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, ()>> {
        let Self {
            name, key, stop, ..
        } = *self;
        let stop = stop?;
        Some(Box::pin(async move {
            stopping(name, &*stop, actor, &key, ctx).await;
        }))
    }

    fn stops(&self) -> bool {
        self.stop.is_some()
    }

    fn set_hook(&mut self, hook: Box<dyn Any>) {
        if let Some(stop) = self::hook::<dyn StopHook<S, K>>(hook) {
            self.stop = Some(stop);
        }
    }
}

/// When an [`At`] fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deadline {
    Monotonic(Instant),
    Wall(SystemTime),
}

impl Deadline {
    /// The wait for it, which the future's owner makes once and polls.
    fn sleep(self) -> Pin<Box<dyn Future<Output = ()>>> {
        match self {
            Self::Monotonic(deadline) => Box::pin(sleep_until(deadline)),
            Self::Wall(deadline) => Box::pin(async move {
                // `wait_wall` ends early on a clock set, so the clock is read again each time
                while let Ok(left) = deadline.duration_since(SystemTime::now()) {
                    if left.is_zero() {
                        break;
                    }
                    wait_wall(left).await;
                }
            }),
        }
    }
}

struct At<H> {
    name: &'static str,
    deadline: Deadline,
    /// Made at the first poll and again when the deadline moves.
    sleep: Option<Pin<Box<dyn Future<Output = ()>>>>,
    /// Fired at this deadline: it waits for a new one.
    fired: bool,
    handler: H,
}

impl<S: Actor, H: StartHook<S, (), ()>> Item<S> for At<H> {
    fn name(&self) -> &'static str {
        self.name
    }

    fn describe(&self) -> String {
        format!("{}(at)", self.name)
    }

    fn same(&self, other: &dyn Item<S>) -> bool {
        same_as(self, other, |_| true)
    }

    fn update(&mut self, newer: Box<dyn Item<S>>) -> Updated {
        let Some(newer) = downcast::<S, Self>(newer) else {
            return Updated::default();
        };
        let changed = newer.deadline != self.deadline;
        if changed {
            self.deadline = newer.deadline;
            self.sleep = None;
            self.fired = false;
        }
        Updated {
            changed,
            due: false,
        }
    }

    fn poll_ready(&mut self, _actor: &mut S, cx: &mut Context<'_>) -> Poll<()> {
        if self.fired {
            return Poll::Pending;
        }
        let deadline = self.deadline;
        self.sleep
            .get_or_insert_with(|| deadline.sleep())
            .as_mut()
            .poll(cx)
    }

    fn fire<'a>(
        &'a mut self,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.fired = true;
        self.handler.call(actor, &(), &(), ctx)
    }
}

struct Held<K, P, St, Sp> {
    name: &'static str,
    key: K,
    params: P,
    start: St,
    stop: Sp,
    /// New params run `start` again in place; otherwise they restart the item.
    in_place: bool,
    /// A start began, so a stop is due.
    started: bool,
    /// New params wait for the update hook.
    update_due: bool,
}

impl<S: Actor, K, P, St, Sp> Item<S> for Held<K, P, St, Sp>
where
    K: PartialEq + Debug + 'static,
    P: PartialEq + Debug + 'static,
    St: StartHook<S, K, P>,
    Sp: StopHook<S, K>,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn describe(&self) -> String {
        format!("{}[{:?}](held, {:?})", self.name, self.key, self.params)
    }

    fn same(&self, other: &dyn Item<S>) -> bool {
        same_as(self, other, |other| other.key == self.key)
    }

    fn restarts_for(&self, newer: &dyn Item<S>) -> bool {
        let newer: &dyn Any = newer;
        !self.in_place
            && newer
                .downcast_ref::<Self>()
                .is_some_and(|newer| newer.params != self.params)
    }

    fn update(&mut self, newer: Box<dyn Item<S>>) -> Updated {
        let Some(newer) = downcast::<S, Self>(newer) else {
            return Updated::default();
        };
        let changed = newer.params != self.params;
        if changed {
            self.params = newer.params;
            self.update_due = true;
        }
        Updated {
            changed,
            due: self.update_due && self.in_place,
        }
    }

    fn poll_ready(&mut self, _actor: &mut S, _cx: &mut Context<'_>) -> Poll<()> {
        Poll::Pending
    }

    fn fire<'a>(
        &'a mut self,
        _actor: &'a mut S,
        _ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        Box::pin(async { Ok(()) })
    }

    fn start<'a>(
        &'a mut self,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, Result<(), S::Error>>> {
        // a start again after a failed one lets go of what that one may have taken
        let again = std::mem::replace(&mut self.started, true);
        self.update_due = false;
        Some(Box::pin(async move {
            if again {
                stopping(self.name, &self.stop, actor, &self.key, ctx).await;
            }
            self.start.call(actor, &self.key, &self.params, ctx).await
        }))
    }

    fn apply<'a>(
        &'a mut self,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, Result<(), S::Error>>> {
        if !std::mem::take(&mut self.update_due) || !self.in_place {
            return None;
        }
        Some(self.start.call(actor, &self.key, &self.params, ctx))
    }

    fn stop<'a>(
        self: Box<Self>,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, ()>> {
        let Self {
            name,
            key,
            stop,
            started,
            ..
        } = *self;
        started.then(|| -> LocalBoxFuture<'a, ()> {
            Box::pin(async move { stopping(name, &stop, actor, &key, ctx).await })
        })
    }

    fn stops(&self) -> bool {
        self.started
    }
}

/// Reads the next line of a followed process, handing the process back with it; a cancel hands
/// it back without a line, so its stop can close its pipes first.
type Reading =
    Pin<Box<dyn Future<Output = (Followed, Option<Result<String, ProcessError>>)> + Send>>;

/// Where a followed process is.
enum Following {
    /// Not started yet, or let go.
    Idle,
    Spawning(LocalBoxFuture<'static, Result<Followed, ProcessError>>),
    Reading {
        reading: Reading,
        cancel: CancellationToken,
    },
    Ended,
}

fn read(mut followed: Followed, cancel: CancellationToken) -> Following {
    let token = cancel.clone();
    Following::Reading {
        reading: Box::pin(async move {
            let line = tokio::select! {
                biased;
                () = token.cancelled() => None,
                // cancel-safe: a line cut short stays in the process's buffer
                line = followed.next_line() => Some(line),
            };
            (followed, line)
        }),
        cancel,
    }
}

struct Child<K, H, M> {
    name: &'static str,
    key: K,
    process: Process,
    handler: H,
    state: Following,
    ready: Option<ProcessEvent>,
    marker: PhantomData<fn() -> M>,
}

impl<S: Actor, K, H, M> Item<S> for Child<K, H, M>
where
    K: PartialEq + Debug + 'static,
    H: ProcessHandler<S, K, M>,
    M: 'static,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn describe(&self) -> String {
        format!("{}[{:?}](process)", self.name, self.key)
    }

    fn same(&self, other: &dyn Item<S>) -> bool {
        same_as(self, other, |other| other.key == self.key)
    }

    fn update(&mut self, _newer: Box<dyn Item<S>>) -> Updated {
        Updated::default()
    }

    fn poll_ready(&mut self, _actor: &mut S, cx: &mut Context<'_>) -> Poll<()> {
        if self.ready.is_some() {
            return Poll::Ready(());
        }
        let (state, event) = match &mut self.state {
            Following::Idle | Following::Ended => return Poll::Pending,
            Following::Spawning(spawning) => match std::task::ready!(spawning.as_mut().poll(cx)) {
                Ok(mut followed) => {
                    let stdin = followed.take_stdin();
                    (
                        read(followed, CancellationToken::new()),
                        Some(ProcessEvent::Started(stdin)),
                    )
                }
                Err(error) => (Following::Ended, Some(ProcessEvent::Ended(error))),
            },
            Following::Reading { reading, cancel } => {
                match std::task::ready!(reading.as_mut().poll(cx)) {
                    (followed, Some(Ok(line))) => (
                        read(followed, cancel.clone()),
                        Some(ProcessEvent::Line(line)),
                    ),
                    (_reaped, Some(Err(error))) => {
                        (Following::Ended, Some(ProcessEvent::Ended(error)))
                    }
                    // only a stop cancels, and it takes the reading first: dropping kills it
                    (_cancelled, None) => (Following::Ended, None),
                }
            }
        };
        self.state = state;
        self.ready = event;
        if self.ready.is_some() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }

    fn fire<'a>(
        &'a mut self,
        actor: &'a mut S,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        match self.ready.take() {
            Some(event) => self.handler.call(actor, &self.key, event, ctx),
            None => Box::pin(async { Ok(()) }),
        }
    }

    fn start<'a>(
        &'a mut self,
        _actor: &'a mut S,
        _ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, Result<(), S::Error>>> {
        debug!(item = self.name, key = ?self.key, "a process starts");
        self.ready = None;
        self.state = Following::Spawning(Box::pin(self.process.clone().follow()));
        None
    }

    fn ended(&self) -> bool {
        matches!(self.state, Following::Ended)
    }

    fn stop<'a>(
        self: Box<Self>,
        _actor: &'a mut S,
        _ctx: &'a mut Ctx<S>,
    ) -> Option<LocalBoxFuture<'a, ()>> {
        if let Following::Reading { reading, cancel } = self.state {
            cancel.cancel();
            // on a task of its own: the stop waits for the process, the actor doesn't
            drop(tokio::spawn(async move {
                let (followed, _cancelled) = reading.await;
                followed.stop().await;
            }));
        }
        None
    }
}
