//! What a service author writes: the [`Service`] trait, and the [`Surface`] it declares its
//! globals and action handlers on, which makes the [`Definition`] the Slint bridge reads and the
//! handler table the actor runs.

use std::any::TypeId;
use std::collections::HashSet;
use std::error::Error as StdError;
use std::future::{Future, ready};
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use super::{
    Actor, Allowed, Ctx, DemandOf, Handler, Handlers, Needs, Reported, Reports, RetryWhen,
    Subscriptions, Unreported, Work,
};
use crate::Recover;
use crate::definition::{
    Activity, Answer, AnyQuery, Callback, Context, Definition, Event, FailureReason, FunctionOver,
    GlobalDef, Project, Query, View, Wants,
};

/// A service: what the runtime starts, restarts and serves, and what its windows see of it.
///
/// The author implements this, declares the service's globals and handlers in
/// [`surface`](Self::surface), and the runtime makes the actor ([`Actor`]) from it.
///
/// The actor lives for one run: an error or a panic drops it, and the next run starts from
/// [`start`](Self::start) again, so every restart begins from fresh state. What outlives a run is
/// the [`Config`](Self::Config), the state last published, and the actions that wait.
pub trait Service: Sized + 'static {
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

    /// The service's error, whose [`Recover`] classification decides what follows a failure.
    type Error: StdError + Recover + 'static;

    /// The view of its first global, whose fields [`Needs`] has accessors for.
    type View: View;

    /// Declares the globals and the handlers of their callbacks. A plain function, walked once per
    /// start of the service and for its [`definition`](Self::definition).
    fn surface(surface: &mut Surface<Self>);

    /// Connects to the backends and reads the first state into `ctx`. The runtime publishes what
    /// `ctx` holds, starts the work, and marks the service available once both are done.
    ///
    /// Runs on the services thread, as a handler does; it may await, and a stop cuts it short.
    /// A start that awaits nothing returns `ready(…)`.
    ///
    /// # Errors
    ///
    /// Any failure, classified by its [`Recover`] implementation; a panic is a
    /// [`Recovery::Retry`](crate::Recovery::Retry).
    fn start(
        config: &Self::Config,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Self::Error>>;

    /// What the service follows and keeps now, for what the windows need ([`Needs`]) and its own
    /// state.
    ///
    /// The runtime calls it after the start, after every handler and every demand change, and
    /// again after any start, stop or update of a work item changed the state, until the work
    /// settles (at most 8 times in a row, then a warning). Items are matched by kind, name and
    /// key: a new one starts, a gone one stops, and a kept one takes its new params in place.
    /// Keep it a plain function of its inputs, quick and without side effects, that never reads
    /// the clock: a deadline comes from the state ([`Subscriptions`]). Nothing by default.
    fn subscriptions(&self, needs: &Needs<Self>) -> Subscriptions<Self> {
        self.work_for(needs.raw())
    }

    /// The name [`subscriptions`](Self::subscriptions) had, for the services not yet ported.
    #[doc(hidden)]
    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }

    /// When a run that ended as [`Recovery::Unavailable`](crate::Recovery::Unavailable) starts
    /// again: once the backend whose absence ended it is back, such as
    /// `RetryWhen::socket(&config.socket)`. `cause` is the error that ended the run, so a service
    /// with several backends waits for the one that was missing. The default is a
    /// [`backoff`](RetryWhen::backoff): at once, then after 500 ms, doubling up to 30 s.
    ///
    /// The runtime restarts the service when it resolves, so it holds at once when the backend is
    /// already back. A wait that fails is logged, and the service tries again after a backoff.
    fn retry_when(_config: &Self::Config, _cause: &Self::Error) -> RetryWhen {
        RetryWhen::backoff()
    }

    /// The name [`retry_when`](Self::retry_when) had: an `async fn` that resolves once the backend
    /// is back, for the services not yet ported. Used while `retry_when` is the default.
    #[doc(hidden)]
    fn wait_for_backend(
        _config: &Self::Config,
        _cause: &Self::Error,
    ) -> impl Future<Output = Result<(), Self::Error>> {
        ready(Ok(()))
    }
}

impl<S: Service> Actor for S {
    const NAME: &'static str = <S as Service>::NAME;
    const QUEUE: usize = <S as Service>::QUEUE;
    const WAIT: Duration = <S as Service>::WAIT;

    type Config = <S as Service>::Config;
    type State = <S as Service>::State;
    type Wants = Wants;
    type Query = AnyQuery;
    type Answer = Answer;
    type Error = <S as Service>::Error;

    fn handlers(handlers: &mut Handlers<Self>) {
        let mut surface = Surface::<S>::new();
        S::surface(&mut surface);
        *handlers = surface.into_handlers();
    }

    fn start(
        config: &Self::Config,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Self::Error>> {
        <S as Service>::start(config, ctx)
    }

    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> {
        S::subscriptions(self, &Needs::new(Arc::new(demand.clone())))
    }

    fn work_for_shared(&self, demand: &Arc<DemandOf<Self>>) -> Work<Self> {
        S::subscriptions(self, &Needs::new(Arc::clone(demand)))
    }

    fn retry_when(config: &Self::Config, cause: &Self::Error) -> RetryWhen {
        <S as Service>::retry_when(config, cause)
    }

    fn wait_for_backend(
        config: &Self::Config,
        cause: &Self::Error,
    ) -> impl Future<Output = Result<(), Self::Error>> {
        <S as Service>::wait_for_backend(config, cause)
    }
}

/// What a global declares besides its view, in the order its `.slint` file lists it, whatever the
/// order the author wrote it in.
#[derive(Debug)]
struct Declared {
    make: fn() -> GlobalDef,
    actions: Vec<(TypeId, Step)>,
    functions: Vec<Step>,
    queries: Vec<Step>,
    activities: Vec<Step>,
    events: Vec<Step>,
    attempts: Option<Step>,
}

type Step = fn(GlobalDef) -> GlobalDef;

impl Declared {
    fn global(self) -> GlobalDef {
        let steps = self
            .actions
            .into_iter()
            .map(|(_, step)| step)
            .chain(self.functions)
            .chain(self.queries)
            .chain(self.activities)
            .chain(self.events)
            .chain(self.attempts);
        steps.fold((self.make)(), |global, step| step(global))
    }
}

/// Where a [`Service`] declares its globals and the handlers of their callbacks.
#[derive(Debug)]
pub struct Surface<S: Service> {
    globals: Vec<Declared>,
    internal: Vec<DefinitionStep>,
    handlers: Handlers<S>,
    events: HashSet<TypeId>,
}

type DefinitionStep = fn(Definition) -> Definition;

/// What the service `S` declares, as plain data the Slint bridge reads.
pub(crate) fn definition_of<S: Service>() -> Definition {
    let mut surface = Surface::<S>::new();
    S::surface(&mut surface);
    surface.into_definition()
}

impl<S: Service> Surface<S> {
    fn new() -> Self {
        Self {
            globals: Vec::new(),
            internal: Vec::new(),
            handlers: Handlers::empty(),
            events: HashSet::new(),
        }
    }

    /// Declares the global of view `V`, which shows the service's state. The first one is the
    /// default of the service.
    pub fn global<V: Project<S::State>>(&mut self) -> Global<'_, S, V> {
        let index = self.globals.len();
        self.globals.push(Declared {
            make: GlobalDef::new::<V, S::State>,
            actions: Vec::new(),
            functions: Vec::new(),
            queries: Vec::new(),
            activities: Vec::new(),
            events: Vec::new(),
            attempts: None,
        });
        Global {
            surface: self,
            index,
            declared: PhantomData,
        }
    }

    /// An action no callback sends: the runtime, IPC or another service does, by its name.
    pub fn internal<A, H, M>(&mut self, handler: H) -> &mut Self
    where
        A: Callback,
        A::Attempt: Allowed<Unreported>,
        H: Handler<S, A, M>,
        M: 'static,
    {
        self.handlers.action::<A, H, M>(handler);
        self.internal.push(Definition::internal::<A>);
        self
    }

    fn into_definition(self) -> Definition {
        let definition = Definition::new(<S as Service>::NAME).waiting(<S as Service>::WAIT);
        let definition = self
            .globals
            .into_iter()
            .fold(definition, |definition, global| {
                definition.global(global.global())
            });
        self.internal
            .into_iter()
            .fold(definition, |definition, step| step(definition))
    }

    fn into_handlers(mut self) -> Handlers<S> {
        self.handlers.declare_events(self.events);
        self.handlers
    }
}

/// A global being declared on a [`Surface`]: `R` is the reason of its attempts, [`Unreported`]
/// until [`failure`](Self::failure) says one.
#[derive(Debug)]
pub struct Global<'a, S: Service, V, R = Unreported> {
    surface: &'a mut Surface<S>,
    /// Its place among the surface's globals.
    index: usize,
    declared: PhantomData<fn() -> (V, R)>,
}

#[expect(
    clippy::return_self_not_must_use,
    reason = "a surface declares a global with a chain that ends in a statement"
)]
impl<'a, S: Service, V: View, R: Reason> Global<'a, S, V, R> {
    /// Changes what the global declares: it is always there, `global` having pushed it.
    fn declare(&mut self, change: impl FnOnce(&mut Declared)) {
        if let Some(declared) = self.surface.globals.get_mut(self.index) {
            change(declared);
        }
    }

    /// Names the reason `F` of this global's attempts: what an action's `Done<F>` and a query's
    /// attempt fail with. Required by a global with an attempt.
    pub fn failure<F: FailureReason>(mut self) -> Global<'a, S, V, F> {
        self.declare(|declared| declared.attempts = Some(attempts_of::<V, F>));
        Global {
            surface: self.surface,
            index: self.index,
            declared: PhantomData,
        }
    }

    /// Declares the callback of action `A` and registers its `handler`; `A` is the type of the
    /// handler's second parameter. An action with an attempt has a handler that returns
    /// `Done<…>` with this global's [`failure`](Self::failure).
    pub fn action<A, H, M>(mut self, handler: H) -> Self
    where
        A: Callback,
        A::Attempt: Reported<<H as Handler<S, A, M>>::Reason>,
        H: Handler<S, A, M>,
        <H as Handler<S, A, M>>::Reason: Reports<R>,
        M: 'static,
    {
        self.surface.handlers.action::<A, H, M>(handler);
        self.declare(|declared| {
            if declared
                .actions
                .iter()
                .all(|(id, _)| *id != TypeId::of::<A>())
            {
                declared
                    .actions
                    .push((TypeId::of::<A>(), GlobalDef::action::<A>));
            }
        });
        self
    }

    /// Declares the query `Q`, which the actor answers ([`Ctx::answer`]).
    pub fn query<Q: Query>(mut self) -> Self
    where
        Q::Attempt: Allowed<R>,
    {
        self.declare(|declared| declared.queries.push(GlobalDef::query::<Q>));
        self
    }

    /// Declares the function `F`, which the UI thread answers with its context `C`: the view's,
    /// or one of its own, which the global shares with the functions of its type.
    pub fn function<F, C>(mut self) -> Self
    where
        F: FunctionOver<S::State, C, R>,
        F::Attempt: Allowed<R>,
        C: Context,
    {
        self.declare(|declared| declared.functions.push(R::function::<F, S::State, C>));
        self
    }

    /// Declares the activity `A`.
    pub fn activity<A: Activity>(mut self) -> Self {
        self.declare(|declared| declared.activities.push(GlobalDef::activity::<A>));
        self
    }

    /// Declares the event `E`, which [`Ctx::emit`] sends.
    pub fn event<E: Event>(mut self) -> Self {
        self.surface.events.insert(TypeId::of::<E>());
        self.declare(|declared| declared.events.push(GlobalDef::event::<E>));
        self
    }
}

fn attempts_of<V: View, F: FailureReason>(global: GlobalDef) -> GlobalDef {
    global.attempts::<V, F>()
}

/// The reason of a global's attempts as the surface carries it: a [`FailureReason`], or
/// [`Unreported`] for a global without one.
pub trait Reason: Sized + 'static {
    #[doc(hidden)]
    fn function<F, State, C>(global: GlobalDef) -> GlobalDef
    where
        F: FunctionOver<State, C, Self>,
        State: Default + Send + Sync + 'static,
        C: Context;
}

impl Reason for Unreported {
    fn function<F, State, C>(global: GlobalDef) -> GlobalDef
    where
        F: FunctionOver<State, C, Self>,
        State: Default + Send + Sync + 'static,
        C: Context,
    {
        global.function::<F, State, C>()
    }
}

impl<R: FailureReason> Reason for R {
    fn function<F, State, C>(global: GlobalDef) -> GlobalDef
    where
        F: FunctionOver<State, C, Self>,
        State: Default + Send + Sync + 'static,
        C: Context,
    {
        global.function_failing::<F, State, C, R>()
    }
}
