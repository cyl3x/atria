//! What a service declares about itself, as plain data the runtime's Slint bridge consumes, without
//! naming Slint.
//!
//! That is the service's [`Definition`], its globals ([`GlobalDef`]) with their properties,
//! actions, queries, activities and events, the [`Value`]s they convert to and from, the generated
//! `.slint` text of each global, and the [`Tables`](crate::runtime::Tables) that map elements and
//! events to globals and globals to services.
//!
//! A service crate writes Rust types and derives the rest:
//! - [`Shape`] for the structs and enums that cross to a config;
//! - [`View`] for a global's properties, which [`Project`] fills from the service's state;
//! - `Action` for an action and its Slint callback ([`Callback`]);
//! - [`Query`] for a query with arguments, which the actor answers, or with [`Function`] (or
//!   [`FunctionOver`], from the latest state) the UI thread at once; [`Activity`] for an element a
//!   window places, [`Event`] for a handler a window declares.
//!
//! The service itself implements [`Service`](crate::actor::Service), whose `surface` declares the
//! globals and registers the action handlers.
//!
//! The definition, the derived traits and the demand types are plain data that cross threads;
//! [`Value`], [`GlobalDef::show_with`], [`Answer::to_value`] and the [`Contexts`] a global's view
//! and functions share are for the UI thread, where images live.

pub(crate) mod attempt_types;
pub(crate) mod attempts;
mod builtin;
mod check;
mod demand;
mod kinds;
mod pam;
mod pointer;
mod shape;
mod slint;
pub(crate) mod tables;
mod value;

#[doc(hidden)]
pub mod __private;

use std::any::{Any, TypeId};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

pub use atria_macros::{
    Action, Activity, Event, FailureReason, Query, Shape, View, failure_reason,
};
pub(crate) use attempt_types::Failure;
pub use attempt_types::{
    AttemptDecl, AttemptTarget, AttemptType, AttemptsDef, FailureReason, FeedDecl,
};
pub use attempts::{AttemptKey, AttemptStatus, AttemptValue, Failed, Shared, TargetValue};
pub(crate) use attempts::{Attempts, Call, Ended};
pub use builtin::{Color, KeyboardModifiers, MouseCursor, PointerEventButton, PointerEventKind};
pub use check::{GeneratedError, check_generated};
pub use demand::{Answer, AnyQuery, Demanded, Wants};
pub use kinds::{
    Activity, Argument, Callback, Context, Event, Function, FunctionOver, Join, ListDef, Needed,
    ParameterDef, Progress, Project, PropertyDef, PropertyId, Query, RateDef, ReadDef, View,
};
pub use pam::PamNotice;
pub use pointer::PointerScrollSource;
pub use shape::{Angle, Declarations, Length, Shape};
pub use value::{ArgumentError, Value};

use crate::actor::{ActionKind, Actor, Demand, Unreported};
use crate::{CacheStats, Cached, UnavailableReason};

/// An actor with a Slint surface: its demand types are this module's, and its definition says
/// what its globals declare. Every [`Service`](crate::actor::Service) is one.
pub trait Service: Actor<Wants = Wants, Query = AnyQuery, Answer = Answer> {
    /// What the service declares.
    fn definition() -> Definition;
}

impl<S: crate::actor::Service> Service for S {
    fn definition() -> Definition {
        crate::actor::service::definition_of::<S>()
    }
}

/// What one service declares: its globals, as plain data. Built once per start of the service.
#[derive(Debug)]
pub struct Definition {
    /// The service's name ([`Actor::NAME`]).
    pub service: &'static str,
    /// Its globals, usually one.
    pub globals: Vec<GlobalDef>,
    /// Its internal actions: those no global's callback sends, which the runtime, IPC or another
    /// service sends by name.
    pub internal: Vec<ActionDef>,
    /// How long a call waits for the service when it isn't available ([`Actor::WAIT`]).
    pub wait: Duration,
    /// The actions its surface gave a second handler, which replaced the first; [`check_generated`]
    /// refuses them.
    pub twice: Vec<&'static str>,
}

impl Definition {
    /// A definition of the service `service`, without globals yet.
    pub fn new(service: &'static str) -> Self {
        Self {
            service,
            globals: Vec::new(),
            internal: Vec::new(),
            wait: Duration::from_secs(10),
            twice: Vec::new(),
        }
    }

    /// Sets how long a call waits for the service when it isn't available.
    #[must_use]
    pub const fn waiting(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    /// Adds `global` after the others. The failure types an earlier global declares are imported
    /// from its file, not declared again.
    #[must_use]
    pub fn global(mut self, mut global: GlobalDef) -> Self {
        // the service's failure types are declared by the first global that has attempts; the
        // others import them
        if let Some(attempts) = &global.attempts
            && let Some(first) = self.globals.iter().find(|known| {
                known
                    .attempts
                    .as_ref()
                    .is_some_and(|known| known.reason_type == attempts.reason_type)
            })
        {
            let file = first.file();
            for name in [&attempts.failure_type, &attempts.reason_type] {
                global.declarations.import_from(name, &file);
            }
        }
        self.globals.push(global);
        self
    }

    /// Leaves out the global called `name`, with its library file and its `Needed`.
    ///
    /// For a service that serves a global of which only one service may be registered. The
    /// service's handlers for the global's actions stay and are never called.
    #[must_use]
    pub fn without_global(mut self, name: &str) -> Self {
        self.globals.retain(|global| global.name != name);
        self
    }

    /// Adds the internal action `A`: it has no Slint callback, and is found by its name
    /// ([`internal_action`](Self::internal_action)).
    #[must_use]
    pub fn internal<A: Callback>(mut self) -> Self {
        // its argument types are declared in no file
        self.internal
            .push(action_def::<A>(&mut Declarations::default()));
        self
    }

    /// The internal action called `name`, to parse a call of it into the service's mailbox; `None`
    /// for a name no internal action has.
    pub fn internal_action(&self, name: &str) -> Option<&ActionDef> {
        self.internal.iter().find(|action| action.name == name)
    }

    /// The actor's demand from what the counting windows do.
    ///
    /// It holds the rate-driven properties at the shortest interval asked (a plain read asking for
    /// the default), the watched ones read, the placed activities with their parameters joined,
    /// and the queries asked, each once. A call whose arguments don't parse is left out and handed
    /// to `refused`.
    pub fn demand(
        &self,
        demanded: &Demanded,
        refused: &mut dyn FnMut(ArgumentError),
    ) -> Demand<Wants, AnyQuery> {
        let mut wants = Wants::default();
        let mut queries = Vec::new();
        let mut seen = HashSet::new();
        for global in &self.globals {
            let calls = || {
                demanded
                    .calls
                    .iter()
                    .filter(move |call| call.global == global.name)
            };
            for rate in &global.rates {
                let asked = calls()
                    .filter(|call| call.callback == rate.name)
                    .filter_map(|call| match rate.interval(&call.arguments) {
                        Ok(interval) => Some(interval),
                        Err(error) => {
                            refused(error);
                            None
                        }
                    })
                    // an interval of 0 asks nothing
                    .filter(|interval| !interval.is_zero())
                    .min();
                // `if S.has-temp: Text { text: S.temp-every(10s) }` reads every 10 s: the `has-…`
                // read would undo a slower rate it stands beside
                let plain = demanded.reads.contains(&rate.property)
                    || (asked.is_none() && demanded.presence.contains(&rate.property));
                let joined = match (plain.then_some(rate.default), asked) {
                    (Some(default), Some(asked)) => Some(default.min(asked)),
                    (default, asked) => default.or(asked),
                };
                if joined.is_some() {
                    wants.set_read(rate.property, joined);
                }
            }
            for (index, property) in global.properties.iter().enumerate() {
                if let Some(read) = property.read
                    && read.rate.is_none()
                    && read.property.index == index
                    && (demanded.reads.contains(&read.property)
                        || demanded.presence.contains(&read.property))
                {
                    wants.set_read(read.property, None);
                }
            }
            for activity in &global.activities {
                let mut placed = calls()
                    .filter(|call| call.callback == activity.callback)
                    .map(|call| call.arguments.as_slice());
                (activity.place)(&mut placed, &mut wants, refused);
            }
            for function in global.functions.iter().filter(|f| !f.reads.is_empty()) {
                // a function's attempt reads what the answer reads
                if calls().any(|call| {
                    call.callback == function.name || Some(call.callback) == function.attempt
                }) {
                    for &property in function.reads {
                        // a rate-driven property is read at its default rate
                        let rate = global.rates.iter().find(|rate| rate.property == property);
                        if !wants.reads(property) {
                            wants.set_read(property, rate.map(|rate| rate.default));
                        }
                    }
                }
            }
            for query in &global.queries {
                // a query's attempt is a way to ask it too
                let asked = calls().filter(|call| {
                    call.callback == query.name || Some(call.callback) == query.attempt
                });
                for call in asked {
                    match query.parse(&call.arguments, call.window_scale) {
                        Ok(parsed) => {
                            if seen.insert(parsed.clone()) {
                                queries.push(parsed);
                            }
                        }
                        Err(error) => refused(error),
                    }
                }
            }
        }
        Demand { wants, queries }
    }

    /// The attempts the counting windows watch: each call of an action's `-attempt` callback,
    /// once. A call whose arguments aren't a target is kept, and reads `idle`: no action call
    /// makes its key.
    pub fn watched(&self, demanded: &Demanded) -> Vec<AttemptKey> {
        let mut keys = Vec::new();
        for global in &self.globals {
            for action in &global.actions {
                let Some(attempt) = action.attempt else {
                    continue;
                };
                let calls = demanded
                    .calls
                    .iter()
                    .filter(|call| call.global == global.name && call.callback == attempt.callback);
                for call in calls {
                    let key = AttemptKey::new(
                        global.name,
                        action.name,
                        call.arguments.iter().map(TargetValue::of),
                    );
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
        }
        keys
    }

    /// The handler `event` calls and its arguments, for delivery; `None` for an event of a type
    /// none of the globals declares.
    ///
    /// `event` is the event itself, `&*event` of one that [`Events`](crate::runtime::Events) hands
    /// over: a box of it is another type.
    pub fn event(&self, event: &dyn Any) -> Option<(&EventDef, Vec<Value>)> {
        let id = event.type_id();
        self.globals
            .iter()
            .flat_map(|global| &global.events)
            .find(|declared| declared.type_id == id)
            .and_then(|declared| Some((declared, (declared.to_values)(event)?)))
    }

    /// The elements that are placed only in `Logic` windows: the servers and agents.
    pub fn logic_only(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.globals
            .iter()
            .flat_map(|global| &global.activities)
            .filter(|activity| activity.logic_only)
            .map(|activity| activity.element)
    }
}

/// One global: its properties, its callbacks, the queries and activity probes its bindings call,
/// the handlers its events call, and the generated file that declares them.
pub struct GlobalDef {
    /// The global's name.
    pub name: &'static str,
    /// Its doc.
    pub doc: &'static str,
    /// The doc of `available`, empty for the standard one; `None` without availability. With
    /// it, the first two properties are `available` and `availability`.
    pub availability: Option<&'static str>,
    /// When the runtime runs the service though no window references the global.
    pub needed: Needed,
    /// The properties, in the order of the view's fields, each `has-…` before its field.
    pub properties: Vec<PropertyDef>,
    /// The actions' callbacks.
    pub actions: Vec<ActionDef>,
    /// The rate asks, `<property>-every(interval)`, one per rate-driven property.
    pub rates: Vec<RateAskDef>,
    /// The functions, which the UI thread answers at once.
    pub functions: Vec<FunctionDef>,
    /// The queries, which the actor answers.
    pub queries: Vec<QueryDef>,
    /// The activities.
    pub activities: Vec<ActivityDef>,
    /// The events.
    pub events: Vec<EventDef>,
    /// The attempt types, for a global that has an action or a query with an attempt.
    pub attempts: Option<AttemptsDef>,
    declarations: Declarations,
    /// The view's context.
    context: ContextDef,
    show: ShowFn,
    focus: FocusFn,
    narrow: NarrowFn,
}

type FocusFn = fn(&dyn Any) -> Option<String>;
type NarrowFn = fn(&dyn Any) -> Option<UnavailableReason>;
type ShowFn = fn(Option<&dyn Any>, &mut Shown, &Contexts, &mut dyn FnMut(usize, Value));

impl fmt::Debug for GlobalDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlobalDef")
            .field("name", &self.name)
            .field("properties", &self.properties)
            .field("actions", &self.actions)
            .field("rates", &self.rates)
            .field("functions", &self.functions)
            .field("queries", &self.queries)
            .field("activities", &self.activities)
            .field("events", &self.events)
            .finish_non_exhaustive()
    }
}

const AVAILABLE_DOC: &str =
    "Whether the service reaches its backend. Lists are empty and values default while it doesn't.";

const AVAILABILITY_DOC: &str = "`available`, or why the service doesn't reach its backend.";

/// The library file that declares `ServiceAvailability`.
const AVAILABILITY_FILE: &str = "availability.slint";

/// The value of a global's `availability` while the service is unavailable for `reason`, or
/// available without one.
pub fn availability_value(reason: Option<UnavailableReason>) -> Value {
    Value::variant(
        "ServiceAvailability",
        reason.map_or("available", UnavailableReason::variant),
    )
}

impl GlobalDef {
    /// The global of view `V`, which shows the service's `State`: its properties and its rate
    /// asks, without callbacks, queries, activities or events yet.
    pub fn new<V: Project<State>, State: 'static>() -> Self {
        let mut properties = Vec::new();
        let mut declarations = Declarations::default();
        if let Some(doc) = V::AVAILABILITY {
            declarations.import("ServiceAvailability", AVAILABILITY_FILE);
            let doc = if doc.is_empty() { AVAILABLE_DOC } else { doc };
            properties.push(PropertyDef {
                name: "available",
                doc: Cow::Borrowed(doc),
                slint_type: Cow::Borrowed("bool"),
                read: None,
                list: None,
                long: false,
                activity: None,
            });
            properties.push(PropertyDef {
                name: "availability",
                doc: Cow::Borrowed(AVAILABILITY_DOC),
                slint_type: Cow::Borrowed("ServiceAvailability"),
                read: None,
                list: None,
                long: false,
                activity: None,
            });
        }
        V::properties(&mut properties, &mut declarations);
        let rates = properties
            .iter()
            .enumerate()
            .filter_map(|(index, property)| {
                let read = property.read?;
                let rate = read.rate?;
                (read.property.index == index).then(|| RateAskDef {
                    name: rate.ask,
                    property: read.property,
                    default: rate.default,
                    returns: property.slint_type.clone(),
                })
            })
            .collect();
        Self {
            name: V::GLOBAL,
            doc: V::DOC,
            availability: V::AVAILABILITY,
            needed: V::NEEDED,
            properties,
            actions: Vec::new(),
            rates,
            functions: Vec::new(),
            queries: Vec::new(),
            activities: Vec::new(),
            events: Vec::new(),
            attempts: None,
            declarations,
            context: ContextDef::of::<V::Context>(),
            show: show_view::<V, State>,
            focus: focus_view::<V, State>,
            narrow: narrow_view::<V, State>,
        }
    }

    /// The output that has the focus in `state`, the service's published state, when this
    /// global's view says.
    pub fn focused_output(&self, state: &dyn Any) -> Option<String> {
        (self.focus)(state)
    }

    /// Why this global can't work in `state`, the service's published state, though the service
    /// runs ([`Project::unavailable`]); `None` while it can, and for a global without availability.
    pub fn unavailable(&self, state: &dyn Any) -> Option<UnavailableReason> {
        (self.availability.is_some())
            .then(|| (self.narrow)(state))
            .flatten()
    }

    /// Adds function `F`, which the UI thread answers at once with the context `C`.
    ///
    /// It answers from its arguments ([`Function`]), or from them and the service's latest
    /// `State` too ([`FunctionOver`]).
    #[must_use]
    pub fn function<F, State, C>(self) -> Self
    where
        F: FunctionOver<State, C>,
        State: Default + Send + Sync + 'static,
        C: Context,
    {
        self.function_by::<F, State, C, Unreported>(call_attempt_plain::<F, State, C>)
    }

    /// Adds the function `F` of a global whose attempts fail with `R`: its own attempt says
    /// [`Progress<R>`].
    #[must_use]
    pub fn function_failing<F, State, C, R>(self) -> Self
    where
        F: FunctionOver<State, C, R>,
        State: Default + Send + Sync + 'static,
        C: Context,
        R: FailureReason,
    {
        self.function_by::<F, State, C, R>(call_attempt::<F, State, C, R>)
    }

    fn function_by<F, State, C, R>(mut self, call_attempt: CallAttemptFn) -> Self
    where
        F: FunctionOver<State, C, R>,
        State: Default + Send + Sync + 'static,
        C: Context,
    {
        let mut arguments = Vec::new();
        F::arguments(&mut arguments, &mut self.declarations);
        self.functions.push(FunctionDef {
            name: F::NAME,
            doc: F::DOC,
            arguments,
            returns: <F::Answer as Shape>::slint_type(),
            over_state: F::OVER_STATE,
            reads: F::READS,
            attempt: F::ATTEMPT,
            context: ContextDef::of::<C>(),
            call: call_function::<F, State, C, R>,
            call_attempt,
        });
        self
    }

    /// What the global's view and functions share, one context of each type, the view's first.
    ///
    /// For the UI thread to make once per global and hand to every
    /// [`show_with`](Self::show_with) and [`FunctionDef::call`].
    pub fn contexts(&self) -> Contexts {
        let mut contexts = Contexts::default();
        let functions = self.functions.iter().map(|function| function.context);
        for context in std::iter::once(self.context).chain(functions) {
            if contexts.find(context.id).is_none() {
                contexts.entries.push((context, (context.make)()));
            }
        }
        contexts
    }

    /// Adds the callback of action `A`.
    #[must_use]
    pub fn action<A: Callback>(mut self) -> Self {
        let action = action_def::<A>(&mut self.declarations);
        self.actions.push(action);
        self
    }

    /// Declares the attempt types of this global, whose calls fail with reason `R`.
    ///
    /// They are `<Global>Attempt`, `<Global>Failure` and `R` itself, or an import of the last two
    /// when another global of the service declares them first ([`Definition::global`]).
    #[must_use]
    pub fn attempts<V: View, R: FailureReason>(mut self) -> Self {
        AttemptType::<V, R>::declare(&mut self.declarations);
        self.attempts = Some(AttemptsDef::of::<V, R>());
        self
    }

    /// Adds the query `Q`.
    #[must_use]
    pub fn query<Q: Query>(mut self) -> Self {
        let mut arguments = Vec::new();
        Q::arguments(&mut arguments, &mut self.declarations);
        self.queries.push(QueryDef {
            name: Q::NAME,
            doc: Q::DOC,
            arguments,
            returns: <Q::Answer as Shape>::slint_type(),
            attempt: Q::ATTEMPT,
            parse: parse_query::<Q>,
            find: demand::find::<Q>,
            pending_value: pending_value::<Q>,
        });
        self
    }

    /// Adds activity `A`: its probe here, and its element.
    #[must_use]
    pub fn activity<A: Activity>(mut self) -> Self {
        let mut parameters = Vec::new();
        A::parameters(&mut parameters, &mut self.declarations);
        self.activities.push(ActivityDef {
            element: A::ELEMENT,
            callback: A::CALLBACK,
            doc: A::DOC,
            parameters,
            logic_only: A::LOGIC,
            place: place_joined::<A>,
        });
        self
    }

    /// Adds event `E`: its handler is `<global>-<event>`, such as `audio-sink-changed`.
    #[must_use]
    pub fn event<E: Event>(mut self) -> Self {
        let mut arguments = Vec::new();
        E::arguments(&mut arguments, &mut self.declarations);
        self.events.push(EventDef {
            callback: format!("{}{}", self.event_prefix(), E::NAME),
            global: self.name,
            doc: E::DOC,
            arguments,
            reply: E::REPLY,
            input: E::INPUT,
            type_id: TypeId::of::<E>(),
            to_values: event_values::<E>,
        });
        self
    }

    /// What every handler of the global's events starts with, such as `audio-`: a config's
    /// callback named so is taken for one of them.
    pub fn event_prefix(&self) -> String {
        format!("{}-", kebab(self.name))
    }

    /// The library file's name, such as `audio.slint`.
    pub fn file(&self) -> String {
        format!("{}.slint", self.name.to_lowercase())
    }

    /// The named types the global's file declares, in the order it declares them.
    pub fn declarations(&self) -> &Declarations {
        &self.declarations
    }

    /// Every name the global's file exports: its types, the global, and its activities'
    /// elements, as the library's index lists them.
    pub fn exports(&self) -> Vec<Cow<'static, str>> {
        let mut names = self.declarations.names().to_vec();
        names.push(Cow::Borrowed(self.name));
        names.extend(
            self.activities
                .iter()
                .map(|activity| Cow::Borrowed(activity.element)),
        );
        names
    }

    /// The actions that report through the attempt of an action that isn't on this global or has
    /// none, or whose target fields differ in type from that action's.
    pub fn stray_feeds(&self) -> Vec<&'static str> {
        fn types<'a>(
            action: &'a ActionDef,
            target: &[usize],
        ) -> Vec<Option<&'a Cow<'static, str>>> {
            target
                .iter()
                .map(|at| {
                    action
                        .arguments
                        .get(*at)
                        .map(|argument| &argument.slint_type)
                })
                .collect()
        }
        let owned = |name: &str| {
            self.actions
                .iter()
                .find(|action| action.name == name && action.attempt.is_some())
        };
        self.actions
            .iter()
            .filter_map(|action| {
                let feed = action.feeds?;
                let same_types = owned(feed.action).is_some_and(|owner| {
                    let owner_target = owner.attempt.map_or(&[][..], |attempt| attempt.target);
                    types(action, feed.target) == types(owner, owner_target)
                });
                (!same_types).then_some(action.name)
            })
            .collect()
    }

    /// The names of callbacks that end in `-attempt` without being an action's, a query's or a
    /// function's attempt: a config would take them for one.
    pub fn stray_attempts(&self) -> Vec<&'static str> {
        let own: Vec<&str> = self
            .actions
            .iter()
            .filter_map(|action| action.attempt.map(|attempt| attempt.callback))
            .chain(self.queries.iter().filter_map(|query| query.attempt))
            .chain(
                self.functions
                    .iter()
                    .filter_map(|function| function.attempt),
            )
            .collect();
        let named = self
            .actions
            .iter()
            .map(|action| action.name)
            .chain(self.rates.iter().map(|rate| rate.name))
            .chain(self.functions.iter().map(|function| function.name))
            .chain(self.queries.iter().flat_map(|query| [query.name]))
            .chain(self.activities.iter().map(|activity| activity.callback));
        named
            .filter(|name| name.ends_with("-attempt") && !own.contains(name))
            .collect()
    }

    /// The `.slint` file that declares the global ([`file`](Self::file)).
    pub fn slint(&self) -> String {
        slint::source(self)
    }

    /// What the pure callback or callback `name` of the global is, for the runtime to connect
    /// it; `None` for a name the global doesn't declare.
    pub fn callable(&self, name: &str) -> Option<Callable<'_>> {
        if let Some(action) = self.actions.iter().find(|action| action.name == name) {
            return Some(Callable::Action(action));
        }
        if let Some(rate) = self.rates.iter().find(|rate| rate.name == name) {
            return Some(Callable::Rate(rate));
        }
        if let Some(function) = self.functions.iter().find(|function| function.name == name) {
            return Some(Callable::Function(function));
        }
        if let Some(query) = self.queries.iter().find(|query| query.name == name) {
            return Some(Callable::Query(query));
        }
        if let Some(action) = self.actions.iter().find(|action| {
            action
                .attempt
                .is_some_and(|attempt| attempt.callback == name)
        }) {
            return Some(Callable::ActionAttempt(action));
        }
        if let Some(query) = self
            .queries
            .iter()
            .find(|query| query.attempt == Some(name))
        {
            return Some(Callable::QueryAttempt(query));
        }
        if let Some(function) = self
            .functions
            .iter()
            .find(|function| function.attempt == Some(name))
        {
            return Some(Callable::FunctionAttempt(function));
        }
        self.activities
            .iter()
            .find(|activity| activity.callback == name)
            .map(Callable::Activity)
    }

    /// Projects `state`, the service's state, to the view and calls `set` with each property that
    /// changed since `shown`, by index; every one the first time. UI thread.
    ///
    /// `contexts` are the global's ([`contexts`](Self::contexts)). `None` shows the view's
    /// default: before the first state, and while the service is unavailable for a global with
    /// availability. The availability properties are the runtime's to set.
    ///
    /// `contexts` keep `state` for the functions over it ([`FunctionDef::over_state`]), whose
    /// bindings are to run again now, and the pass of every cache in them ends after the
    /// projection ([`Context::caches`]).
    pub fn show_with(
        &self,
        state: Option<&Arc<dyn Any + Send + Sync>>,
        shown: &mut Shown,
        contexts: &Contexts,
        set: &mut dyn FnMut(usize, Value),
    ) {
        contexts.latest.replace(state.cloned());
        let state = state.map(|state| &**state as &dyn Any);
        (self.show)(state, shown, contexts, set);
        contexts.end_of_pass();
    }

    /// [`show_with`](Self::show_with) with the view's context made for this call alone, kept
    /// for no function: for a test that shows the view without a window.
    pub fn show(
        &self,
        state: Option<&dyn Any>,
        shown: &mut Shown,
        set: &mut dyn FnMut(usize, Value),
    ) {
        let mut contexts = Contexts::default();
        contexts.entries.push((self.context, (self.context.make)()));
        (self.show)(state, shown, &contexts, set);
        contexts.end_of_pass();
    }

    /// The index of `available` and of `availability`, for a global with availability.
    pub fn availability_properties(&self) -> Option<(usize, usize)> {
        self.availability.map(|_| (0, 1))
    }
}

/// What a global showed last in the windows, for [`GlobalDef::show`] to diff against. UI thread;
/// one per global.
#[derive(Default)]
pub struct Shown(Option<Box<dyn Any>>);

impl fmt::Debug for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shown")
            .field("shown", &self.0.is_some())
            .finish()
    }
}

fn focus_view<V: Project<State>, State: 'static>(state: &dyn Any) -> Option<String> {
    V::focused_output(state.downcast_ref::<State>()?)
}

fn narrow_view<V: Project<State>, State: 'static>(state: &dyn Any) -> Option<UnavailableReason> {
    V::unavailable(state.downcast_ref::<State>()?)
}

fn show_view<V: Project<State>, State: 'static>(
    state: Option<&dyn Any>,
    shown: &mut Shown,
    contexts: &Contexts,
    set: &mut dyn FnMut(usize, Value),
) {
    let view = match state.and_then(<dyn Any>::downcast_ref::<State>) {
        Some(state) => match contexts.get::<V::Context>() {
            Some(context) => V::project(state, context),
            None => V::project(state, &V::Context::default()),
        },
        None => V::default(),
    };
    if let Some(previous) = shown
        .0
        .as_mut()
        .and_then(|previous| previous.downcast_mut::<V>())
    {
        view.diff(Some(previous), set);
        *previous = view;
    } else {
        view.diff(None, set);
        shown.0 = Some(Box::new(view));
    }
}

/// What a callback or pure callback of a global is ([`GlobalDef::callable`]).
#[derive(Debug, Clone, Copy)]
pub enum Callable<'a> {
    /// An action: parse the call and send it to the service's mailbox.
    Action(&'a ActionDef),
    /// A rate ask: answer with the property's own value, read from the common property.
    Rate(&'a RateAskDef),
    /// A function: answer at once with [`FunctionDef::call`]; it asks the service nothing.
    Function(&'a FunctionDef),
    /// A query: answer with the stored answer ([`QueryDef::answer`]), its pending value until
    /// then.
    Query(&'a QueryDef),
    /// An activity's probe: answer `true`; that the call is live is the activity.
    Activity(&'a ActivityDef),
    /// An action's attempt: how the latest call of the action on the target went, from the
    /// service's table of attempts.
    ActionAttempt(&'a ActionDef),
    /// A query's attempt: whether the query is answered yet, or failed.
    QueryAttempt(&'a QueryDef),
    /// A function over the state's attempt: answered at once with [`FunctionDef::call_attempt`].
    FunctionAttempt(&'a FunctionDef),
}

/// An action's callback.
#[derive(Debug)]
pub struct ActionDef {
    /// Its name.
    pub name: &'static str,
    /// Its doc.
    pub doc: &'static str,
    /// Its arguments.
    pub arguments: Vec<Argument>,
    /// Whether the window asks for an activation token first ([`Callback::ACTIVATES`]).
    pub activates: bool,
    /// Whether its `x` and `y` are a point in the calling window ([`Callback::WINDOW_POINT`]).
    pub window_point: bool,
    /// What it does: it sets a value, or does something once.
    pub kind: ActionKind,
    /// The positions among its arguments of the fields that name its target.
    pub target: &'static [usize],
    /// Its attempt: the pure callback that reads it, and the arguments that name its target.
    pub attempt: Option<AttemptDecl>,
    /// The attempt of another action it reports through, when it has none of its own.
    pub feeds: Option<FeedDecl>,
    /// The action type's id, to find its handler.
    pub type_id: TypeId,
    parse: fn(&[Value], Option<String>) -> Result<crate::actor::BoxedAction, ArgumentError>,
}

impl ActionDef {
    /// The action a call with `arguments` stands for, for the service's mailbox; `token` as
    /// [`Callback::parse`] takes it.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    pub fn parse(
        &self,
        arguments: &[Value],
        token: Option<String>,
    ) -> Result<crate::actor::BoxedAction, ArgumentError> {
        (self.parse)(arguments, token)
    }
}

fn action_def<A: Callback>(declarations: &mut Declarations) -> ActionDef {
    let mut arguments = Vec::new();
    A::arguments(&mut arguments, declarations);
    ActionDef {
        name: A::NAME,
        doc: A::DOC,
        arguments,
        activates: A::ACTIVATES,
        window_point: A::WINDOW_POINT,
        kind: A::KIND,
        target: A::TARGET,
        attempt: A::ATTEMPT,
        feeds: A::FEEDS,
        type_id: TypeId::of::<A>(),
        parse: parse_action::<A>,
    }
}

fn parse_action<A: Callback>(
    arguments: &[Value],
    token: Option<String>,
) -> Result<crate::actor::BoxedAction, ArgumentError> {
    A::parse(arguments, token).map(crate::actor::BoxedAction::new)
}

/// A rate ask, `<property>-every(interval: duration)`: the property's value, read at least that
/// often while a counting window's binding asks.
#[derive(Debug, Clone, PartialEq)]
pub struct RateAskDef {
    /// Its name.
    pub name: &'static str,
    /// The property it reads.
    pub property: PropertyId,
    /// The interval a plain read of the property asks for.
    pub default: Duration,
    /// The property's Slint type, which it returns.
    pub returns: Cow<'static, str>,
}

impl RateAskDef {
    /// The shortest interval a rate ask reads at: a sample costs a wakeup and often a syscall,
    /// and a window shows no change faster than this.
    pub const FLOOR: Duration = Duration::from_millis(100);

    /// The interval a call asks for: 0 for none, at least [`FLOOR`](Self::FLOOR) for one.
    ///
    /// # Errors
    ///
    /// When the call has no single duration.
    pub fn interval(&self, arguments: &[Value]) -> Result<Duration, ArgumentError> {
        let [interval] = arguments else {
            return Err(__private::arity(self.name, 1, arguments.len()));
        };
        let interval: Duration = __private::argument(self.name, 1, "interval", interval)?;
        Ok(if interval.is_zero() {
            interval
        } else {
            interval.max(Self::FLOOR)
        })
    }
}

/// A function: a pure callback the UI thread answers at once ([`Function`]).
pub struct FunctionDef {
    /// Its name.
    pub name: &'static str,
    /// Its doc.
    pub doc: &'static str,
    /// Its arguments.
    pub arguments: Vec<Argument>,
    /// The answer's Slint type.
    pub returns: Cow<'static, str>,
    /// Whether the answer is worked out from the service's latest state ([`FunctionOver`]): a
    /// binding that calls it is to run again whenever [`GlobalDef::show_with`] shows a state.
    pub over_state: bool,
    /// The properties a counting window's call keeps read ([`FunctionOver::READS`]).
    pub reads: &'static [PropertyId],
    /// The name of its attempt callback, when it has one (`#[query(attempt)]`).
    pub attempt: Option<&'static str>,
    context: ContextDef,
    call: CallFn,
    call_attempt: CallAttemptFn,
}

type CallFn = fn(&Contexts, &[Value], f32) -> Result<Value, ArgumentError>;

type CallAttemptFn = fn(&Contexts, &[Value], f32) -> Result<AttemptValue, ArgumentError>;

impl fmt::Debug for FunctionDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FunctionDef")
            .field("name", &self.name)
            .field("arguments", &self.arguments)
            .field("returns", &self.returns)
            .field("over_state", &self.over_state)
            .finish_non_exhaustive()
    }
}

impl FunctionDef {
    /// The answer to a call with `arguments`, worked out with the global's `contexts`
    /// ([`GlobalDef::contexts`]). UI thread.
    ///
    /// A function over the state gets the state they keep: the one [`GlobalDef::show_with`]
    /// showed last, the state's default before it showed one or while it shows none. A context
    /// they lack is made for this call alone.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    pub fn call(
        &self,
        contexts: &Contexts,
        arguments: &[Value],
        window_scale: f32,
    ) -> Result<Value, ArgumentError> {
        (self.call)(contexts, arguments, window_scale)
    }

    /// How the answer to a call with `arguments` is ([`FunctionOver::attempt_over`]), from the
    /// state the contexts keep, as [`call`](Self::call) answers. UI thread.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    pub fn call_attempt(
        &self,
        contexts: &Contexts,
        arguments: &[Value],
        window_scale: f32,
    ) -> Result<AttemptValue, ArgumentError> {
        (self.call_attempt)(contexts, arguments, window_scale)
    }
}

fn call_function<F, State, C, R>(
    contexts: &Contexts,
    arguments: &[Value],
    window_scale: f32,
) -> Result<Value, ArgumentError>
where
    F: FunctionOver<State, C, R>,
    State: Default + Send + Sync + 'static,
    C: Context,
{
    let function = F::parse(arguments, window_scale)?;
    let made;
    let context = if let Some(context) = contexts.get::<C>() {
        context
    } else {
        made = C::default();
        &made
    };
    // held for the call: a new state shown meanwhile doesn't free this one
    let state = contexts.state::<State>();
    let answer = match (*state).downcast_ref::<State>() {
        Some(state) => function.answer_over(state, context),
        None => function.answer_over(&State::default(), context),
    };
    Ok(Shape::to_value(&answer))
}

fn call_attempt<F, State, C, R>(
    contexts: &Contexts,
    arguments: &[Value],
    window_scale: f32,
) -> Result<AttemptValue, ArgumentError>
where
    F: FunctionOver<State, C, R>,
    State: Default + Send + Sync + 'static,
    C: Context,
    R: FailureReason,
{
    Ok(attempt_progress::<F, State, C, R>(contexts, arguments, window_scale)?.value())
}

fn call_attempt_plain<F, State, C>(
    contexts: &Contexts,
    arguments: &[Value],
    window_scale: f32,
) -> Result<AttemptValue, ArgumentError>
where
    F: FunctionOver<State, C>,
    State: Default + Send + Sync + 'static,
    C: Context,
{
    Ok(
        attempt_progress::<F, State, C, Unreported>(contexts, arguments, window_scale)?
            .plain_value(),
    )
}

fn attempt_progress<F, State, C, R>(
    contexts: &Contexts,
    arguments: &[Value],
    window_scale: f32,
) -> Result<Progress<R>, ArgumentError>
where
    F: FunctionOver<State, C, R>,
    State: Default + Send + Sync + 'static,
    C: Context,
{
    let function = F::parse(arguments, window_scale)?;
    let made;
    let context = if let Some(context) = contexts.get::<C>() {
        context
    } else {
        made = C::default();
        &made
    };
    let state = contexts.state::<State>();
    Ok(match (*state).downcast_ref::<State>() {
        Some(state) => function.attempt_over(state, context),
        None => function.attempt_over(&State::default(), context),
    })
}

/// A type of context a global's view or function has: how it is made, and how its caches are
/// found.
#[derive(Clone, Copy)]
struct ContextDef {
    id: TypeId,
    make: fn() -> Box<dyn Any>,
    caches: CachesFn,
}

/// Hands each cache of a context, erased, to the callback.
type CachesFn = fn(&dyn Any, &mut dyn FnMut(&dyn Cached));

impl ContextDef {
    fn of<C: Context>() -> Self {
        Self {
            id: TypeId::of::<C>(),
            make: || Box::new(C::default()),
            caches: |context, each| {
                if let Some(context) = context.downcast_ref::<C>() {
                    context.caches(each);
                }
            },
        }
    }
}

/// What a global's view and functions share on the UI thread ([`Context`]), one of each type.
///
/// It also holds the state the view showed last, for the functions over the state:
/// [`GlobalDef::contexts`] makes it, [`GlobalDef::show_with`] keeps the state.
#[derive(Default)]
pub struct Contexts {
    entries: Vec<(ContextDef, Box<dyn Any>)>,
    /// The state shown last; `None` before one, and while the view shows its default.
    latest: RefCell<Option<Arc<dyn Any + Send + Sync>>>,
    /// The state's default, made once, for the functions while no state is shown.
    fallback: RefCell<Option<Arc<dyn Any + Send + Sync>>>,
}

impl Contexts {
    fn find(&self, id: TypeId) -> Option<&dyn Any> {
        self.entries
            .iter()
            .find_map(|(known, context)| (known.id == id).then_some(&**context))
    }

    fn get<C: 'static>(&self) -> Option<&C> {
        self.find(TypeId::of::<C>())?.downcast_ref()
    }

    /// The state shown last, its default while none is.
    fn state<S: Default + Send + Sync + 'static>(&self) -> Arc<dyn Any + Send + Sync> {
        if let Some(latest) = &*self.latest.borrow()
            && latest.is::<S>()
        {
            return Arc::clone(latest);
        }
        let mut fallback = self.fallback.borrow_mut();
        match &*fallback {
            Some(made) if made.is::<S>() => Arc::clone(made),
            _ => Arc::clone(fallback.insert(Arc::new(S::default()))),
        }
    }

    /// What every cache the contexts hold keeps, for `atria msg stats`.
    pub fn cache_stats(&self) -> Vec<CacheStats> {
        let mut stats = Vec::new();
        for (context, value) in &self.entries {
            (context.caches)(&**value, &mut |cache| stats.push(cache.stats()));
        }
        stats
    }

    /// Ends the pass of every cache the contexts hold.
    fn end_of_pass(&self) {
        for (context, value) in &self.entries {
            (context.caches)(&**value, &mut |cache| cache.end_of_pass());
        }
    }
}

impl fmt::Debug for Contexts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Contexts")
            .field("count", &self.entries.len())
            .finish_non_exhaustive()
    }
}

/// A query of a global: a pure callback with arguments that the actor answers, as its file
/// declares it.
#[derive(Debug)]
pub struct QueryDef {
    /// Its name.
    pub name: &'static str,
    /// Its doc.
    pub doc: &'static str,
    /// Its arguments.
    pub arguments: Vec<Argument>,
    /// The answer's Slint type.
    pub returns: Cow<'static, str>,
    /// The name of the pure callback that says whether the query is answered, or failed: its
    /// attempt.
    pub attempt: Option<&'static str>,
    parse: fn(&[Value], f32) -> Result<AnyQuery, ArgumentError>,
    find: FindFn,
    pending_value: fn() -> Value,
}

type FindFn = for<'a> fn(
    &[Value],
    f32,
    &'a HashMap<AnyQuery, Answer>,
) -> Result<Option<&'a Answer>, ArgumentError>;

impl QueryDef {
    /// The ask a call with `arguments` in a window at `window_scale` stands for, which finds its
    /// answer in the service's snapshot.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    pub fn parse(&self, arguments: &[Value], window_scale: f32) -> Result<AnyQuery, ArgumentError> {
        (self.parse)(arguments, window_scale)
    }

    /// The answer in `answers`, a snapshot's, to a call with `arguments`; `None` while it is
    /// pending.
    ///
    /// A hash lookup, without an [`AnyQuery`] made of the call: a binding calls this at every
    /// evaluation.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    pub fn answer<'a>(
        &self,
        arguments: &[Value],
        window_scale: f32,
        answers: &'a HashMap<AnyQuery, Answer>,
    ) -> Result<Option<&'a Answer>, ArgumentError> {
        (self.find)(arguments, window_scale, answers)
    }

    /// What the query answers until its answer comes: the default of the answer's type.
    pub fn pending_value(&self) -> Value {
        (self.pending_value)()
    }
}

fn parse_query<Q: Query>(
    arguments: &[Value],
    window_scale: f32,
) -> Result<AnyQuery, ArgumentError> {
    Q::parse(arguments, window_scale).map(AnyQuery::new)
}

fn pending_value<Q: Query>() -> Value {
    Shape::to_value(&Q::Answer::default())
}

/// An activity: its element, and the probe of the global the element calls.
pub struct ActivityDef {
    /// The element's name.
    pub element: &'static str,
    /// The probe's name.
    pub callback: &'static str,
    /// The element's doc.
    pub doc: &'static str,
    /// The element's parameters.
    pub parameters: Vec<ParameterDef>,
    /// Whether it is placed only in `Logic` windows.
    pub logic_only: bool,
    place: PlaceFn,
}

type PlaceFn = fn(&mut dyn Iterator<Item = &[Value]>, &mut Wants, &mut dyn FnMut(ArgumentError));

impl fmt::Debug for ActivityDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActivityDef")
            .field("element", &self.element)
            .field("parameters", &self.parameters)
            .field("logic_only", &self.logic_only)
            .finish_non_exhaustive()
    }
}

/// Parses each placed element's parameters, joins them, and places the result in `wants`.
fn place_joined<A: Activity>(
    placed: &mut dyn Iterator<Item = &[Value]>,
    wants: &mut Wants,
    refused: &mut dyn FnMut(ArgumentError),
) {
    let joined = placed
        .filter_map(|arguments| match A::parse(arguments) {
            Ok(activity) => Some(activity),
            Err(error) => {
                refused(error);
                None
            }
        })
        .reduce(A::join);
    if let Some(joined) = joined {
        wants.set_placed(joined);
    }
}

/// An event's handler.
pub struct EventDef {
    /// The handler's name, `<global>-<event>`.
    pub callback: String,
    /// The global whose event it is.
    pub global: &'static str,
    /// Its doc.
    pub doc: &'static str,
    /// Its arguments.
    pub arguments: Vec<Argument>,
    /// Whether it answers the window that last called an action of its global
    /// ([`Event::REPLY`]).
    pub reply: bool,
    /// Whether it is someone's input at a device ([`Event::INPUT`]).
    pub input: bool,
    type_id: TypeId,
    to_values: fn(&dyn Any) -> Option<Vec<Value>>,
}

impl fmt::Debug for EventDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventDef")
            .field("callback", &self.callback)
            .field("arguments", &self.arguments)
            .finish_non_exhaustive()
    }
}

fn event_values<E: Event>(event: &dyn Any) -> Option<Vec<Value>> {
    event.downcast_ref::<E>().map(E::to_values)
}

/// A name in kebab case, as Slint writes it: a hyphen before an uppercase letter that follows a
/// lowercase letter or a digit, and before a digit that follows a letter (`PowerProfiles` is
/// `power-profiles`, `Ghz5` is `ghz-5`).
pub(crate) fn kebab(name: &str) -> String {
    let mut out = String::new();
    let mut previous: Option<char> = None;
    for c in name.chars() {
        let boundary = previous.is_some_and(|before| {
            (c.is_uppercase() && (before.is_lowercase() || before.is_ascii_digit()))
                || (c.is_ascii_digit() && before.is_alphabetic())
        });
        if boundary {
            out.push('-');
        }
        out.extend(c.to_lowercase());
        previous = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_kebab_cased_at_word_and_digit_boundaries() {
        assert_eq!(kebab("PowerProfiles"), "power-profiles");
        assert_eq!(kebab("Ghz5"), "ghz-5");
        assert_eq!(kebab("Wpa2Psk"), "wpa-2-psk");
        assert_eq!(kebab("Audio"), "audio");
    }

    #[test]
    fn availability_values_name_every_reason() {
        assert_eq!(
            availability_value(None),
            Value::variant("ServiceAvailability", "available")
        );
        for reason in UnavailableReason::ALL {
            assert_eq!(
                availability_value(Some(reason)),
                Value::variant("ServiceAvailability", reason.variant())
            );
            assert_eq!(reason.variant().replace('-', " "), reason.as_str());
        }
    }
}
