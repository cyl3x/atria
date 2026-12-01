//! What each derive implements: [`View`] (with [`Project`]) for a global's properties,
//! [`Callback`] for an action's Slint callback, [`Query`] for an ask with arguments (and
//! [`Function`] or [`FunctionOver`], by hand, for one the UI thread answers), [`Activity`] for an
//! element a window places, and [`Event`] for a handler a window declares; the [`Context`] a
//! global's view and functions share on the UI thread; and the plain descriptors they fill.

use std::borrow::Cow;
use std::fmt;
use std::hash::Hasher;
use std::time::Duration;

use super::{
    ArgumentError, AttemptDecl, AttemptValue, Declarations, Failure, FailureReason, FeedDecl,
    Shape, Value,
};
use crate::Cached;
use crate::UnavailableReason;
use crate::actor::{ActionType, Unreported, failed_of};

/// A global's properties, derived with `#[derive(View)]`.
///
/// It is the struct a service's state is projected to ([`Project`]); its fields are the
/// properties and its doc comments are the file's docs.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a view",
    note = "derive it: `#[derive(View)]` with `#[view(global = \"Name\")]`"
)]
pub trait View: Default + PartialEq + 'static {
    /// What the projection gets besides the state ([`Project::project`]): `#[view(context = …)]`,
    /// `()` by default.
    ///
    /// Such as the [`ImageCache`](crate::ImageCache) its pictures come from. The global's
    /// functions with a context of this type share it.
    type Context: Context;

    /// The global's name.
    const GLOBAL: &'static str;

    /// The global's doc, from the view's doc comment.
    const DOC: &'static str;

    /// The doc of the global's `available` property, empty for the standard one; `None` for a
    /// global without `available` and `availability`.
    ///
    /// With them, those are its first two properties.
    const AVAILABILITY: Option<&'static str>;

    /// When the runtime runs the service whatever the config references.
    const NEEDED: Needed = Needed::ByReference;

    /// Adds the properties, in the order of the fields, to `properties`, and the declarations of
    /// the types they use to `declarations`.
    fn properties(properties: &mut Vec<PropertyDef>, declarations: &mut Declarations);

    /// Calls `set` with each property whose field differs from `previous`'s, by its index among
    /// the global's properties: all of them without a `previous`.
    fn diff(&self, previous: Option<&Self>, set: &mut dyn FnMut(usize, Value));
}

/// How a [`View`] shows a service's state: on the UI thread, at every state it publishes.
#[diagnostic::on_unimplemented(
    message = "the view `{Self}` doesn't show `{State}`",
    label = "a global's view is projected from the service's state",
    note = "implement `Project<{State}>` for `{Self}`: `fn project(state: &{State}, (): &()) -> \
            Self`, or with the view's context in place of `()`"
)]
pub trait Project<State>: View {
    /// The view of `state`, made with the global's `context`. A plain function of them: it can
    /// join, convert and filter, and be tested without a window. UI thread.
    fn project(state: &State, context: &Self::Context) -> Self;

    /// The name of the output that has the focus, when `state` says.
    ///
    /// The runtime delivers an event, and runs a handler `atria msg call` names, in the window on
    /// that output. Only a compositor's global overrides it.
    fn focused_output(_state: &State) -> Option<String> {
        None
    }

    /// Why this global can't work though its service runs, when `state` says.
    ///
    /// `NotSupported` for a protocol the compositor lacks, `Starting` while it hasn't said. The
    /// runtime then shows `available` false and this reason as `availability`, with the view's
    /// default in place of its projection, so `if Global.available:` is the one guard. Only a
    /// global with availability reads it. None by default.
    fn unavailable(_state: &State) -> Option<UnavailableReason> {
        None
    }
}

/// What a global's view and functions share on the UI thread, such as an
/// [`ImageCache`](crate::ImageCache) or the locale.
///
/// It is made once per global ([`GlobalDef::contexts`](super::GlobalDef::contexts)), one of each
/// type, and handed to the projection ([`View::Context`]) and to every function whose context is
/// of its type. `()` is the context of none.
pub trait Context: Default + 'static {
    /// Hands each cache it holds to `each`. None by default.
    ///
    /// Every cache's pass ends after each pass of the global's view ([`Cached::end_of_pass`]), so
    /// an image cache drops the pictures that pass and the functions' calls since the one before
    /// didn't ask for.
    fn caches(&self, _each: &mut dyn FnMut(&dyn Cached)) {}
}

impl Context for () {}

/// A view that is the state itself: a service that publishes what it holds needs no projection.
impl<V: View + Clone> Project<V> for V {
    fn project(state: &V, _context: &Self::Context) -> Self {
        state.clone()
    }
}

/// An action's Slint callback: the name a config calls, the arguments it passes, and how they
/// parse. Derived with the action (`#[derive(Action)]`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an action with a callback",
    note = "derive it: `#[derive(Action)]`"
)]
pub trait Callback: ActionType + Sized {
    /// [`HasAttempt`](crate::actor::HasAttempt) for an action with an attempt or one that reports
    /// through another's, [`NoAttempt`](crate::actor::NoAttempt) for any other: what a [`Surface`](crate::actor::Surface) checks its handler
    /// and its global's failure against.
    type Attempt;

    /// The callback's name: the type's name in kebab case (`ConnectAccessPoint` is
    /// `connect-access-point`).
    const NAME: &'static str;

    /// The callback's doc comment, which the generated file shows to config authors.
    const DOC: &'static str;

    /// Whether the window asks the compositor for an xdg-activation token before the action is
    /// sent.
    ///
    /// The window hands it to [`parse`](Self::parse). For an action that starts or raises another
    /// application.
    const ACTIVATES: bool = false;

    /// Whether the `x` and `y` arguments are a point in the calling window's coordinates, which
    /// the runtime turns into the compositor's layout coordinates before it parses the call.
    const WINDOW_POINT: bool = false;

    /// The positions among the arguments of the fields that name the action's target: a setter's
    /// (what a newer call replaces by), and an action's with an attempt. Empty for none.
    const TARGET: &'static [usize] = &[];

    /// The names of the fields that name the action's target, in [`TARGET`](Self::TARGET)'s order:
    /// what an action that reports through this one's attempt (`reports = …`) finds among its own.
    const TARGET_NAMES: &'static [&'static str] = &[];

    /// The action's attempt, when it has one (`#[action(attempt, target = …)]`).
    const ATTEMPT: Option<AttemptDecl> = None;

    /// The attempt of another action the action reports through (`#[action(reports = Other)]`).
    const FEEDS: Option<FeedDecl> = None;

    /// Adds the arguments, in order, to `arguments`, and the declarations of their types to
    /// `declarations`.
    fn arguments(arguments: &mut Vec<Argument>, declarations: &mut Declarations);

    /// The action a call with `arguments` stands for; `token` is the activation token, when
    /// [`ACTIVATES`](Self::ACTIVATES) asked for one and the compositor gave it.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    fn parse(arguments: &[Value], token: Option<String>) -> Result<Self, ArgumentError>;

    /// The arguments a call passes for this action, as [`parse`](Self::parse) takes them: for a
    /// test that drives a global without a window.
    fn to_values(&self) -> Vec<Value>;
}

/// A pure callback with arguments and an answer (`#[derive(Query)]`). Declared with
/// `Global::query`, it is an ask, which the actor answers asynchronously
/// ([`Ctx::answer`](crate::actor::Ctx::answer)): each argument set is asked once while a
/// counting window's binding calls it. With [`Function`] or [`FunctionOver`] and declared with
/// `Global::function`, it is a function, which the UI thread answers synchronously.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a query",
    note = "derive it: `#[derive(Query)]` with `#[query(answer = <Type>)]`"
)]
pub trait Query: Clone + PartialEq + fmt::Debug + Send + Sync + 'static {
    /// [`HasAttempt`](crate::actor::HasAttempt) for a query with an attempt
    /// (`#[query(attempt)]`), [`NoAttempt`](crate::actor::NoAttempt) for any other.
    type Attempt;

    /// The answer: a [`Shape`], whose default is the pending value until the answer comes.
    type Answer: Shape + Default + Clone + PartialEq + fmt::Debug + Send + Sync;

    /// The pure callback's name, the type's in kebab case.
    const NAME: &'static str;

    /// The name of the pure callback that says how the query is answered, when it has an attempt
    /// (`#[query(attempt)]`).
    const ATTEMPT: Option<&'static str> = None;

    /// The pure callback's doc comment, which the generated file shows to config authors.
    const DOC: &'static str;

    /// Adds the arguments, in order, to `arguments`, and the declarations of their types and of
    /// the answer's to `declarations`.
    fn arguments(arguments: &mut Vec<Argument>, declarations: &mut Declarations);

    /// The query a call with `arguments` stands for, made in a window at `window_scale`.
    ///
    /// A field marked `#[query(window_scale)]` takes it, so the same call in windows of two scales
    /// is two queries.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    fn parse(arguments: &[Value], window_scale: f32) -> Result<Self, ArgumentError>;

    /// The arguments a call passes for this query, as [`parse`](Self::parse) takes them.
    fn to_values(&self) -> Vec<Value>;

    /// Feeds every field to `state` ([`Shape::hash_value`]), for the index of the answers: so its
    /// [`PartialEq`] compares every field too, as a derived one does.
    fn hash_query(&self, state: &mut dyn Hasher);
}

/// A function: answered synchronously on the UI thread, from its arguments and the global's
/// context `C` alone, without the actor, such as `Clock.format(time, pattern)`. A binding calls
/// it at every evaluation and gets the answer in the same call, never a pending value, so a value
/// that changes every minute doesn't blank for a round trip to the services thread.
/// Implemented by hand on a type that derives [`Query`] (its arguments, name and answer), with
/// the context `()` unless it names one (`impl Function<ClockContext> for Format`), and
/// declared with `Global::function`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a function",
    note = "derive `Query` for its arguments and answer, and implement `Function` (or \
            `FunctionOver`, for an answer from the state) to answer it on the UI thread"
)]
pub trait Function<C: Context = ()>: Query {
    /// The answer to the call `self` stands for. UI thread; it must not block.
    fn answer(&self, context: &C) -> Self::Answer;
}

/// A function over the state: answered synchronously on the UI thread, from its arguments and
/// the service's latest `State` as the windows show it, such as a search through a list the state
/// holds, which answers in the frame that asks instead of a pending value per keystroke. Before
/// the first state and while the service is unavailable, the state is its default. A binding
/// that calls it runs again at every new state. Implemented by hand on a type that derives
/// [`Query`], with the context `C` as for a [`Function`], and declared with
/// `Global::function`; every [`Function`] is one that ignores the state.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a function",
    note = "derive `Query` for its arguments and answer, and implement `Function` or \
            `FunctionOver<{State}>` to answer it on the UI thread"
)]
pub trait FunctionOver<State, C: Context = (), R = Unreported>: Query {
    /// Whether the answer reads the state, so a binding that calls it runs again at every new
    /// one: false only for a [`Function`].
    const OVER_STATE: bool = true;

    /// The view properties the answer reads (`View::FIELD`, of watched or rate-driven ones). None
    /// by default.
    ///
    /// A counting window that calls the function reads them, as one whose binding reads the
    /// property does, so the service keeps them followed while the call stands.
    const READS: &'static [PropertyId] = &[];

    /// The answer to the call `self` stands for, from `state`. UI thread; it must not block.
    fn answer_over(&self, state: &State, context: &C) -> Self::Answer;

    /// How the answer is, for a function that says `#[query(attempt)]`: `busy` while the state
    /// doesn't hold what it needs yet, `done`, or `failed` with the reason. `done` by default.
    ///
    /// It is worked out from `state` as the answer is, and a binding that calls the attempt runs
    /// again at every new state. `R` is the reason of the global's `failure`, which a global with
    /// an attempt names in the impl: `impl FunctionOver<State, Context, Reason>`.
    fn attempt_over(&self, _state: &State, _context: &C) -> Progress<R> {
        Progress::Done
    }
}

/// How the answer of a function over the state is, as [`FunctionOver::attempt_over`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress<R> {
    /// The state doesn't hold what the answer needs yet.
    Busy,
    /// The answer is there.
    Done,
    /// It can't be answered, for the failure.
    Failed(Failure<R>),
}

impl<R: FailureReason> Progress<R> {
    /// The attempt as the config reads it.
    pub(super) fn value(self) -> AttemptValue {
        match self {
            Self::Busy => AttemptValue::BUSY,
            Self::Done => AttemptValue::DONE,
            Self::Failed(failure) => AttemptValue::failed(failed_of(failure)),
        }
    }
}

impl Progress<Unreported> {
    /// The attempt of a function whose global has no reason: it can't fail.
    pub(super) fn plain_value(self) -> AttemptValue {
        match self {
            Self::Busy => AttemptValue::BUSY,
            Self::Done => AttemptValue::DONE,
            Self::Failed(failure) => match failure.reason {},
        }
    }
}

impl<F: Function<C>, State, C: Context, R> FunctionOver<State, C, R> for F {
    const OVER_STATE: bool = false;

    fn answer_over(&self, _state: &State, context: &C) -> Self::Answer {
        self.answer(context)
    }
}

/// An activity, derived with `#[derive(Activity)]`: the generated element `<Element> { … }`.
///
/// It makes the service act while it exists in a counting window, with parameters joined over
/// every element that is placed.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an activity",
    note = "derive it: `#[derive(Activity)]`, with a `#[join(…)]` on each parameter"
)]
pub trait Activity: Clone + PartialEq + fmt::Debug + Default + Send + Sync + 'static {
    /// The element's name: the type's.
    const ELEMENT: &'static str;

    /// The pure callback of the global that the element's probe calls.
    const CALLBACK: &'static str;

    /// The element's doc comment, which the generated file shows to config authors.
    const DOC: &'static str;

    /// Whether it is placed only in a `Logic` window: servers and agents, which must keep
    /// working while no layer window is shown (`#[activity(logic)]`).
    const LOGIC: bool = false;

    /// Adds the parameters, in order, to `parameters`, and the declarations of their types to
    /// `declarations`.
    fn parameters(parameters: &mut Vec<ParameterDef>, declarations: &mut Declarations);

    /// The parameters one placed element has.
    ///
    /// # Errors
    ///
    /// When the arguments aren't the declared ones.
    fn parse(arguments: &[Value]) -> Result<Self, ArgumentError>;

    /// The parameters of `self` and `other` together, each by its join.
    #[must_use]
    fn join(self, other: Self) -> Self;

    /// The arguments an element's probe passes for these parameters.
    fn to_values(&self) -> Vec<Value>;
}

/// An event: a handler a config's window may declare, `<global>-<event>`, which the runtime calls
/// with the event's fields. Derived (`#[derive(Event)]`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an event",
    note = "derive it: `#[derive(Event)]`"
)]
pub trait Event: Send + 'static {
    /// The event's name, the type's in kebab case; the handler adds the global's in front.
    const NAME: &'static str;

    /// The handler's doc comment, which the generated file shows to config authors.
    const DOC: &'static str;

    /// Whether the event answers the window that last called an action of its global
    /// (`#[event(reply)]`), rather than going to the window on the output with the focus.
    ///
    /// Such as the menu a window asked for.
    const REPLY: bool = false;

    /// Whether the event is someone's input at a device (`#[event(input)]`): while the session
    /// is locked, only lock windows hear it.
    const INPUT: bool = false;

    /// Adds the handler's arguments, in order, to `arguments`, and the declarations of their
    /// types to `declarations`.
    fn arguments(arguments: &mut Vec<Argument>, declarations: &mut Declarations);

    /// The arguments the handler is called with.
    fn to_values(&self) -> Vec<Value>;
}

/// When the runtime runs a service whose global no window references.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Needed {
    /// Only while a loaded window references the global.
    #[default]
    ByReference,
    /// Always: the runtime itself needs it (the compositor backend, which says which output has
    /// the focus).
    Always,
    /// While the config has a window of this kind, whether or not that window names the global
    /// (`LockWindow` for the lock).
    WithKind(&'static str),
}

/// A property whose reads the service hears: rate-driven or watched.
///
/// Each such field of a view has one as an associated constant (`SystemView::CPU`), for
/// [`Demand::reads`](crate::actor::Demand::reads) and [`Demand::rate`](crate::actor::Demand::rate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyId {
    /// The global.
    pub global: &'static str,
    /// The property's index among the global's.
    pub index: usize,
}

impl PropertyId {
    /// The property at `index` of `global`.
    pub const fn new(global: &'static str, index: usize) -> Self {
        Self { global, index }
    }
}

/// One property of a global, as the generated file declares it.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyDef {
    /// The name, such as `has-cpu` or `cpu`.
    pub name: &'static str,
    /// The doc, from the field's doc comment.
    pub doc: Cow<'static, str>,
    /// The Slint type.
    pub slint_type: Cow<'static, str>,
    /// Whether a counting window's read of it reaches the service.
    ///
    /// A field's `has-…` property shares the field's, and a read of it is a
    /// [`Demanded::read_presence`](super::Demanded::read_presence).
    pub read: Option<ReadDef>,
    /// How a list's rows are matched when it changes; `None` for a property that isn't a list.
    pub list: Option<ListDef>,
    /// A list that can grow long, which a config shows in a `ListView` (`#[view(long)]`).
    pub long: bool,
    /// The activity element that fills it: it stays empty while no counting window places one
    /// (`#[view(activity = <Type>)]`).
    pub activity: Option<&'static str>,
}

/// What the service hears of a property's reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadDef {
    /// The property the reads count for.
    pub property: PropertyId,
    /// The rate, for a rate-driven property; `None` for a watched one.
    pub rate: Option<RateDef>,
    /// The property is a copy of the one its reads count for (`#[view(from = …)]`), so its doc
    /// says how it is read, as that one's does.
    pub copy: bool,
}

/// A rate-driven property: a read asks for it every `default`, and its rate ask for any other
/// interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateDef {
    /// The interval a plain read asks for.
    pub default: Duration,
    /// The rate ask's name, `<property>-every`.
    pub ask: &'static str,
}

/// How the rows of a list property are matched when it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListDef {
    /// Structs matched by the field with this Slint name, so rows that stay keep their
    /// components.
    Keyed(&'static str),
    /// Structs matched by their place.
    ByPosition,
    /// Plain values, matched by equality.
    Items,
}

/// An argument of a callback or a handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argument {
    /// Its name, which a config's editor shows.
    pub name: &'static str,
    /// Its Slint type.
    pub slint_type: Cow<'static, str>,
}

/// How a parameter of an activity joins over the elements that are placed: windows have no
/// order, so there is no "latest".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    /// The smallest value.
    Min,
    /// The largest value.
    Max,
    /// Every value of every list, each once, in the order first placed.
    Union,
    /// True when any element says so.
    Any,
}

/// A parameter of an activity: an `in property` of its element.
#[derive(Debug, Clone, PartialEq)]
pub struct ParameterDef {
    /// Its name.
    pub name: &'static str,
    /// Its doc.
    pub doc: &'static str,
    /// Its Slint type.
    pub slint_type: Cow<'static, str>,
    /// How it joins.
    pub join: Join,
    /// Its value in an element that doesn't set it: the activity's [`Default`].
    pub default: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_function_of_a_global_without_a_reason_is_busy_or_done() {
        assert_eq!(
            Progress::<Unreported>::Busy.plain_value(),
            AttemptValue::BUSY
        );
        assert_eq!(
            Progress::<Unreported>::Done.plain_value(),
            AttemptValue::DONE
        );
    }
}
