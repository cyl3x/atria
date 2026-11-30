//! Actions and handlers: [`ActionType`] marks a type as an action and says how it queues,
//! [`BoxedAction`] carries one to its actor erased, [`Handlers`] is the actor's table from action type
//! to handler, and [`Handler`] and its kin are what a handler of each shape is, a plain `fn` or
//! an `async fn`.

use std::any::{Any, TypeId, type_name};
use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use super::{Actor, Ctx, LocalBoxFuture, ProcessEvent, short_name};
use crate::definition::Call;

/// What an action does, which decides what a newer call and an unavailable service do to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    /// It wants a value (`set-volume`): a newer call for the same target replaces an older one,
    /// and one sent while the service is unavailable waits for it, within the service's bound.
    Setter,
    /// It does something once (`launch`). Sent while the service is unavailable it waits, as a
    /// setter does, unless it is `no_wait`: it must not run late (a secret, a power action, an
    /// answer to a prompt). With `repeat` every call counts (next track).
    Command {
        /// Whether every call is sent, though one is in flight.
        repeat: bool,
    },
}

/// An action's type: a value a config's callback sends to a service, which one handler takes
/// by value. Usually derived (`#[derive(Action)]`), which is also what keeps a handler from taking
/// a reference to one by mistake, a type no action has.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an action",
    label = "an action handler takes its action by value",
    note = "an action is a type of its own that implements `ActionType` (`#[derive(Action)]`)"
)]
pub trait ActionType: Send + 'static {
    /// What the action does ([`ActionKind`]).
    const KIND: ActionKind = ActionKind::Command { repeat: false };

    /// Whether the action waits, within the service's bound, while the service isn't available,
    /// which also covers a call made while the service first starts. Every action does, except a
    /// `no_wait` command (one that must not run late, such as one carrying a secret), which is
    /// refused at once.
    const WAITS: bool = true;

    /// Whether this action, sent after `waiting`, replaces it while both wait in the queue: a
    /// slider's newer value replaces the older one for the same target, so a busy or restarting
    /// service handles the last value and the queue never fills with stale ones. The default
    /// replaces nothing.
    fn replaces(&self, _waiting: &Self) -> bool {
        false
    }
}

/// An action on its way to an actor: a typed value, matched to its handler by type. Made on any
/// thread, usually by [`Mailbox::act`](crate::runtime::Mailbox::act).
pub struct BoxedAction {
    pub(super) id: TypeId,
    pub(super) name: &'static str,
    pub(super) value: Box<dyn Any + Send>,
    kind: ActionKind,
    pub(super) waits: bool,
    /// When it stops waiting for an unavailable service.
    pub(super) deadline: Option<tokio::time::Instant>,
    /// The call of its attempt, when a window made it with one.
    pub(super) call: Option<Call>,
    replaces: fn(&(dyn Any + Send), &(dyn Any + Send)) -> bool,
}

impl BoxedAction {
    /// `action`, for the actor whose handlers take its type.
    pub fn new<A: ActionType>(action: A) -> Self {
        Self {
            id: TypeId::of::<A>(),
            name: short_name(type_name::<A>()),
            value: Box::new(action),
            kind: A::KIND,
            waits: A::WAITS,
            deadline: None,
            call: None,
            replaces: replaces_as::<A>,
        }
    }

    /// The action with the call of its attempt, which the queue and the actor resolve.
    #[must_use]
    pub fn with_call(mut self, call: Call) -> Self {
        self.call = Some(call);
        self
    }

    /// What the action does.
    pub const fn kind(&self) -> ActionKind {
        self.kind
    }

    /// Whether this action, sent after `waiting`, replaces it ([`ActionType::replaces`]).
    pub(super) fn replaces(&self, waiting: &Self) -> bool {
        self.id == waiting.id && (self.replaces)(&*self.value, &*waiting.value)
    }
}

fn replaces_as<A: ActionType>(newer: &(dyn Any + Send), waiting: &(dyn Any + Send)) -> bool {
    match (newer.downcast_ref::<A>(), waiting.downcast_ref::<A>()) {
        (Some(newer), Some(waiting)) => newer.replaces(waiting),
        _ => false,
    }
}

impl fmt::Debug for BoxedAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxedAction")
            .field("type", &self.name)
            .finish_non_exhaustive()
    }
}

/// What a handler returns: nothing, or a `Result` whose error ends the run, or backs off the work
/// item that returned it ([`Recovery::Backoff`](crate::Recovery::Backoff)).
pub trait Outcome<E>: 'static {
    /// Whether the handler reports its action's attempt itself ([`Done`](super::Done)); one that
    /// returns nothing ends the attempt `done` once it has returned.
    const REPORTS: bool = false;

    /// The reason the handler's attempts fail with: [`Done`](super::Done)'s, or
    /// [`Unreported`](super::Unreported) for a handler that reports none.
    type Reason: 'static;

    /// The outcome as a `Result`, once it has told `ctx` what it says of the action's attempt.
    ///
    /// # Errors
    ///
    /// The handler's error.
    fn finish<S: Actor<Error = E>>(self, ctx: &mut Ctx<S>) -> Result<(), E>;
}

impl<E> Outcome<E> for () {
    type Reason = super::Unreported;

    fn finish<S: Actor<Error = E>>(self, _ctx: &mut Ctx<S>) -> Result<(), E> {
        Ok(())
    }
}

impl<E: 'static> Outcome<E> for Result<(), E> {
    type Reason = super::Unreported;

    fn finish<S: Actor<Error = E>>(self, _ctx: &mut Ctx<S>) -> Result<(), E> {
        self
    }
}

/// The marker of a handler that is a plain `fn`, one that doesn't await.
#[derive(Debug)]
pub enum Plain {}

/// The marker of a handler that is an `async fn`.
#[derive(Debug)]
pub enum Async {}

/// The marker of a plain `fn` that leaves out an argument of type `()`: the hook of a keyed item
/// whose key or params are `()` takes nothing for them, rather than a `&()` that clippy's
/// `trivially_copy_pass_by_ref` refuses.
#[derive(Debug)]
pub enum PlainUnit {}

/// The marker of an `async fn` that leaves out an argument of type `()` ([`PlainUnit`]).
#[derive(Debug)]
pub enum AsyncUnit {}

/// The marker of a plain `fn` of a held item whose key is `()`: it takes the params alone. Apart
/// from [`PlainUnit`], which leaves out unit params, so the two never overlap.
#[derive(Debug)]
pub enum PlainUnitKey {}

/// The marker of an `async fn` of a held item whose key is `()` ([`PlainUnitKey`]).
#[derive(Debug)]
pub enum AsyncUnitKey {}

/// Declares a handler trait for one shape of arguments, with its two implementations: a plain
/// `Fn` ([`Plain`]) and an `AsyncFn` ([`Async`]). The marker keeps them apart, so one method takes
/// both kinds.
macro_rules! handler {
    (
        $(#[$attribute:meta])*
        $name:ident<$($param:ident),*>[$lt:lifetime]($($arg:ident: $arg_ty:ty => $fn_ty:ty),*)
    ) => {
        $(#[$attribute])*
        pub trait $name<S: Actor, $($param,)* M>: 'static {
            /// Whether it reports its action's attempt ([`Outcome::REPORTS`]).
            const REPORTS: bool = false;

            /// The reason its attempts fail with ([`Outcome::Reason`]).
            type Reason: 'static;

            /// Calls the handler.
            fn call<$lt>(
                &$lt self,
                actor: &$lt mut S,
                $($arg: $arg_ty,)*
                ctx: &$lt mut Ctx<S>,
            ) -> LocalBoxFuture<$lt, Result<(), S::Error>>;
        }

        impl<S: Actor, $($param: 'static,)* F, R> $name<S, $($param,)* Plain> for F
        where
            F: Fn(&mut S, $($fn_ty,)* &mut Ctx<S>) -> R + 'static,
            R: Outcome<S::Error>,
        {
            const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
            type Reason = <R as Outcome<S::Error>>::Reason;

            fn call<$lt>(
                &$lt self,
                actor: &$lt mut S,
                $($arg: $arg_ty,)*
                ctx: &$lt mut Ctx<S>,
            ) -> LocalBoxFuture<$lt, Result<(), S::Error>> {
                // inside the future, so the runtime times the call
                Box::pin(async move { self(actor, $($arg,)* &mut *ctx).finish(ctx) })
            }
        }

        impl<S: Actor, $($param: 'static,)* F, R> $name<S, $($param,)* Async> for F
        where
            F: AsyncFn(&mut S, $($fn_ty,)* &mut Ctx<S>) -> R + 'static,
            R: Outcome<S::Error>,
        {
            const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
            type Reason = <R as Outcome<S::Error>>::Reason;

            fn call<$lt>(
                &$lt self,
                actor: &$lt mut S,
                $($arg: $arg_ty,)*
                ctx: &$lt mut Ctx<S>,
            ) -> LocalBoxFuture<$lt, Result<(), S::Error>> {
                Box::pin(async move { self(actor, $($arg,)* &mut *ctx).await.finish(ctx) })
            }
        }
    };
}

handler! {
    /// A handler that takes a value: an action, a call's result or a source's item. A method of
    /// the actor, `fn(&mut self, T, &mut Ctx<Self>)` (the `ctx` may be left out) or an `async fn`, that returns nothing or
    /// `Result<(), Self::Error>`. A closure names its parameters' types, so that it takes any
    /// borrow: `|actor: &mut Self, value: T, ctx: &mut Ctx<Self>|`.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` isn't a handler of `{T}`",
        label = "a handler here is `fn(&mut self, {T})` or `fn(&mut self, {T}, &mut Ctx<Self>)`, or an `async fn`",
        note = "it takes the value by value and returns nothing or `Result<(), <Error>>`; a \
                closure names its parameters' types"
    )]
    Handler<T>['a](value: T => T)
}

/// The marker of a [`Handler`] that is a plain `fn` without the `ctx` argument.
#[derive(Debug)]
pub enum PlainNoCtx {}

/// The marker of a [`Handler`] that is an `async fn` without the `ctx` argument.
#[derive(Debug)]
pub enum AsyncNoCtx {}

impl<S: Actor, T: 'static, F, R> Handler<S, T, PlainNoCtx> for F
where
    F: Fn(&mut S, T) -> R + 'static,
    R: Outcome<S::Error>,
{
    const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
    type Reason = <R as Outcome<S::Error>>::Reason;

    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        value: T,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        Box::pin(async move { self(actor, value).finish(ctx) })
    }
}

impl<S: Actor, T: 'static, F, R> Handler<S, T, AsyncNoCtx> for F
where
    F: AsyncFn(&mut S, T) -> R + 'static,
    R: Outcome<S::Error>,
{
    const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
    type Reason = <R as Outcome<S::Error>>::Reason;

    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        value: T,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        Box::pin(async move { self(actor, value).await.finish(ctx) })
    }
}

handler! {
    /// A handler that takes nothing but the actor: a timer's tick, a held item's start or stop.
    /// `fn(&mut self, &mut Ctx<Self>)` or an `async fn`, that returns nothing or
    /// `Result<(), Self::Error>`.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` isn't a handler here",
        label = "a handler here is `fn(&mut self, &mut Ctx<Self>)`, or an `async fn`",
        note = "it returns nothing or `Result<(), <Error>>`"
    )]
    Hook<>['a]()
}

handler! {
    /// A handler that takes a reference: a keyed timer's tick with its params, or a keyed item's
    /// stop with its key. `fn(&mut self, &X, &mut Ctx<Self>)` or an `async fn`, that returns
    /// nothing or `Result<(), Self::Error>`.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` isn't a handler of `&{X}`",
        label = "a handler here is `fn(&mut self, &{X}, &mut Ctx<Self>)`, or an `async fn`",
        note = "it returns nothing or `Result<(), <Error>>`"
    )]
    HookWith<X>['a](value: &'a X => &X)
}

handler! {
    /// A handler that takes a key and params: a keyed held item's start or update.
    /// `fn(&mut self, &K, &P, &mut Ctx<Self>)` or an `async fn`, that returns nothing or
    /// `Result<(), Self::Error>`.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` isn't a handler of `&{K}` and `&{P}`",
        label = "a handler here is `fn(&mut self, &{K}, &{P}, &mut Ctx<Self>)`, or an `async fn`",
        note = "it returns nothing or `Result<(), <Error>>`"
    )]
    KeyedHook<K, P>['a](key: &'a K => &K, params: &'a P => &P)
}

handler! {
    /// A followed process's handler: `fn(&mut self, &K, ProcessEvent, &mut Ctx<Self>)` or an
    /// `async fn`, that returns nothing or `Result<(), Self::Error>`.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` isn't a process handler of `&{K}`",
        label = "a process handler is `fn(&mut self, &{K}, ProcessEvent, &mut Ctx<Self>)`, or an \
                 `async fn`",
        note = "it returns nothing or `Result<(), <Error>>`"
    )]
    ProcessHandler<K>['a](key: &'a K => &K, event: ProcessEvent => ProcessEvent)
}

/// A handler that runs once, with the result of a call ([`Ctx::spawn`]): a method or closure
/// `FnOnce(&mut Self, T, &mut Ctx<Self>)` or an `AsyncFnOnce`, that returns nothing or
/// `Result<(), Self::Error>`. Being `FnOnce`, a closure may move what it holds into the handler,
/// such as an [`Attempt`](super::Attempt).
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a one-shot handler of `{T}`",
    label = "a handler here is `FnOnce(&mut Self, {T}, &mut Ctx<Self>)`, or an `AsyncFnOnce`",
    note = "it takes the result by value and returns nothing or `Result<(), <Error>>`; a closure \
            names its parameters' types"
)]
pub trait OnceHandler<S: Actor, T, M>: 'static {
    /// Whether it reports its action's attempt ([`Outcome::REPORTS`]): a call whose result it
    /// handles then carries the attempt of the action that made the call.
    const REPORTS: bool = false;

    /// The reason its attempts fail with ([`Outcome::Reason`]).
    type Reason: 'static;

    /// Calls the handler.
    fn call<'a>(
        self,
        actor: &'a mut S,
        value: T,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>>;
}

impl<S: Actor, T: 'static, F, R> OnceHandler<S, T, Plain> for F
where
    F: FnOnce(&mut S, T, &mut Ctx<S>) -> R + 'static,
    R: Outcome<S::Error>,
{
    const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
    type Reason = <R as Outcome<S::Error>>::Reason;

    fn call<'a>(
        self,
        actor: &'a mut S,
        value: T,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        // inside the future, so the runtime times the call
        Box::pin(async move { self(actor, value, &mut *ctx).finish(ctx) })
    }
}

impl<S: Actor, T: 'static, F, R> OnceHandler<S, T, Async> for F
where
    F: AsyncFnOnce(&mut S, T, &mut Ctx<S>) -> R + 'static,
    R: Outcome<S::Error>,
{
    const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
    type Reason = <R as Outcome<S::Error>>::Reason;

    fn call<'a>(
        self,
        actor: &'a mut S,
        value: T,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        Box::pin(async move { self(actor, value, &mut *ctx).await.finish(ctx) })
    }
}

/// Implements a handler trait whose argument of type `()` a function leaves out (`$plain` and
/// `$async`, the markers): `$trait_args` are the trait's arguments after the actor, `$kept` what
/// the function takes besides the actor and the context.
macro_rules! without_unit {
    (
        $name:ident[$($trait_arg:ty),*]<$($param:ident),*>[$lt:lifetime]
        ($($arg:ident: $arg_ty:ty),*) keeps ($($kept:ident: $fn_ty:ty),*) as $plain:ident, $async:ident
    ) => {
        impl<S: Actor, $($param: 'static,)* F, R> $name<S, $($trait_arg,)* $plain> for F
        where
            F: Fn(&mut S, $($fn_ty,)* &mut Ctx<S>) -> R + 'static,
            R: Outcome<S::Error>,
        {
            const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
            type Reason = <R as Outcome<S::Error>>::Reason;

            fn call<$lt>(
                &$lt self,
                actor: &$lt mut S,
                $($arg: $arg_ty,)*
                ctx: &$lt mut Ctx<S>,
            ) -> LocalBoxFuture<$lt, Result<(), S::Error>> {
                Box::pin(async move { self(actor, $($kept,)* &mut *ctx).finish(ctx) })
            }
        }

        impl<S: Actor, $($param: 'static,)* F, R> $name<S, $($trait_arg,)* $async> for F
        where
            F: AsyncFn(&mut S, $($fn_ty,)* &mut Ctx<S>) -> R + 'static,
            R: Outcome<S::Error>,
        {
            const REPORTS: bool = <R as Outcome<S::Error>>::REPORTS;
            type Reason = <R as Outcome<S::Error>>::Reason;

            fn call<$lt>(
                &$lt self,
                actor: &$lt mut S,
                $($arg: $arg_ty,)*
                ctx: &$lt mut Ctx<S>,
            ) -> LocalBoxFuture<$lt, Result<(), S::Error>> {
                Box::pin(async move { self(actor, $($kept,)* &mut *ctx).await.finish(ctx) })
            }
        }
    };
}

// a unit-keyed timer's stop, and a timer's tick with unit params
without_unit!(HookWith[()]<>['a](_unit: &'a ()) keeps () as PlainUnit, AsyncUnit);
// a keyed held item's start and update without params, or without a key
without_unit!(KeyedHook[K, ()]<K>['a](key: &'a K, _unit: &'a ()) keeps (key: &K) as PlainUnit, AsyncUnit);
without_unit!(KeyedHook[(), P]<P>['a](_unit: &'a (), params: &'a P) keeps (params: &P) as PlainUnitKey, AsyncUnitKey);

/// A handler with its action type erased.
trait Erased<S: Actor> {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        action: Box<dyn Any + Send>,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>>;
}

/// A handler of actions of type `A`.
struct Typed<A, H, M>(H, PhantomData<fn(A) -> M>);

impl<S: Actor, A: 'static, H: Handler<S, A, M>, M: 'static> Erased<S> for Typed<A, H, M> {
    fn call<'a>(
        &'a self,
        actor: &'a mut S,
        action: Box<dyn Any + Send>,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        match action.downcast::<A>() {
            Ok(action) => self.0.call(actor, *action, ctx),
            Err(_other) => Box::pin(async { Ok(()) }),
        }
    }
}

/// One row of the table.
pub(super) struct Entry<S: Actor> {
    id: TypeId,
    pub(super) name: &'static str,
    handler: Box<dyn Erased<S>>,
}

impl<S: Actor> Entry<S> {
    pub(super) fn call<'a>(
        &'a self,
        actor: &'a mut S,
        action: Box<dyn Any + Send>,
        ctx: &'a mut Ctx<S>,
    ) -> LocalBoxFuture<'a, Result<(), S::Error>> {
        self.handler.call(actor, action, ctx)
    }
}

/// The action handlers of an actor, by action type: what [`Actor::handlers`] fills. A service
/// fills it through its [`Surface`](super::Surface); an actor without a surface calls the
/// methods itself. A second handler for one action type replaces the first.
pub struct Handlers<S: Actor> {
    actions: Vec<Entry<S>>,
    /// The events a surface declares: what [`Ctx::emit`] checks against. `None` for a table
    /// without a surface.
    events: Option<Arc<HashSet<TypeId>>>,
}

impl<S: Actor> fmt::Debug for Handlers<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.actions.iter().map(|entry| entry.name))
            .finish()
    }
}

impl<S: Actor> Handlers<S> {
    /// The table of `S`.
    pub(crate) fn of() -> Self {
        let mut handlers = Self::empty();
        S::handlers(&mut handlers);
        handlers
    }

    pub(super) const fn empty() -> Self {
        Self {
            actions: Vec::new(),
            events: None,
        }
    }

    /// Takes the events the surface declares.
    pub(super) fn declare_events(&mut self, events: HashSet<TypeId>) {
        self.events = Some(Arc::new(events));
    }

    /// The events the surface declares, when there is one.
    pub(super) fn events(&self) -> Option<Arc<HashSet<TypeId>>> {
        self.events.clone()
    }

    /// Handles actions of type `A` with `handler`, a method `fn(&mut self, A, &mut Ctx<Self>)`
    /// or an `async fn` that returns nothing or `Result<(), Self::Error>` ([`Handler`]). An
    /// error ends the run.
    pub fn action<A: ActionType, H: Handler<S, A, M>, M: 'static>(
        &mut self,
        handler: H,
    ) -> &mut Self {
        self.insert::<A>(Box::new(Typed::<A, H, M>(handler, PhantomData)))
    }

    fn insert<A: ActionType>(&mut self, handler: Box<dyn Erased<S>>) -> &mut Self {
        let entry = Entry {
            id: TypeId::of::<A>(),
            name: short_name(type_name::<A>()),
            handler,
        };
        match self.actions.iter_mut().find(|known| known.id == entry.id) {
            Some(known) => *known = entry,
            None => self.actions.push(entry),
        }
        self
    }

    /// The handler of actions whose type is `id`.
    pub(super) fn find(&self, id: TypeId) -> Option<&Entry<S>> {
        self.actions.iter().find(|entry| entry.id == id)
    }
}
