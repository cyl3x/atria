//! The demand types of every service: [`Wants`], [`AnyQuery`], [`Answer`] and [`Demanded`].
//!
//! [`Wants`] holds the properties the windows read and the activities they place; [`AnyQuery`] and
//! [`Answer`] hold any [`Query`] and its own answer type, with the typed accessors a service's
//! `work` and handlers use; [`Demanded`] is what the windows do, as the runtime collects it.
//!
//! Each query keeps its own answer type, and each activity its own parameters: they are erased
//! into these types and read back by type, so an actor needs no enum of its own and several
//! globals can share one.

use std::any::{Any, TypeId};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use super::{Activity, Failure, FailureReason, PropertyId, Query, Shape, Value};
use crate::actor::{Actor, Ctx, Demand, Snapshot};

/// A value erased with its equality, so the erased types compare and print as it does.
trait Erased: Any + fmt::Debug + Send + Sync {
    fn same(&self, other: &dyn Erased) -> bool;

    fn as_any(&self) -> &dyn Any;
}

impl<T: Any + fmt::Debug + PartialEq + Send + Sync> Erased for T {
    fn same(&self, other: &dyn Erased) -> bool {
        other
            .as_any()
            .downcast_ref::<T>()
            .is_some_and(|other| other == self)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// An erased answer, which also turns itself into a [`Value`].
trait ErasedAnswer: Erased {
    fn to_value(&self) -> Value;
}

impl<T: Shape + fmt::Debug + PartialEq + Send + Sync> ErasedAnswer for T {
    fn to_value(&self) -> Value {
        Shape::to_value(self)
    }
}

/// What the counting windows want of a service besides its queries: the rate-driven and watched
/// properties they read, and the activities they place, each joined over every window. The
/// actor's [`Actor::Wants`] (a [`Service`](crate::actor::Service) has this one). Read it through
/// [`Demand::reads`], [`Demand::rate`] and [`Demand::placed`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wants {
    reads: Vec<(PropertyId, Option<Duration>)>,
    placed: Vec<Placed>,
}

impl Wants {
    /// These wants with `property` read, every `rate` for a rate-driven one: for a test that
    /// states a demand without a window.
    #[must_use]
    pub fn read(mut self, property: PropertyId, rate: Option<Duration>) -> Self {
        self.set_read(property, rate);
        self
    }

    /// These wants with `activity` placed, its parameters joined already: for a test that states
    /// a demand without a window.
    #[must_use]
    pub fn place<A: Activity>(mut self, activity: A) -> Self {
        self.set_placed(activity);
        self
    }

    pub(super) fn set_read(&mut self, property: PropertyId, rate: Option<Duration>) {
        match self.reads.iter_mut().find(|(read, _)| *read == property) {
            Some((_, held)) => *held = rate,
            None => self.reads.push((property, rate)),
        }
    }

    pub(super) fn set_placed<A: Activity>(&mut self, activity: A) {
        self.placed.retain(|placed| !placed.0.as_any().is::<A>());
        self.placed.push(Placed(Arc::new(activity)));
    }

    /// Whether a counting window reads `property`.
    pub fn reads(&self, property: PropertyId) -> bool {
        self.reads.iter().any(|(read, _)| *read == property)
    }

    /// How often the rate-driven `property` is read: the shortest interval asked, the property's
    /// default for a plain read. `None` for a property that is only watched, or that nothing reads.
    pub fn rate(&self, property: PropertyId) -> Option<Duration> {
        self.reads
            .iter()
            .find_map(|(read, rate)| (*read == property).then_some(*rate)?)
    }

    /// The parameters of activity `A`, joined over every placed element; `None` while none is.
    pub fn placed<A: Activity>(&self) -> Option<&A> {
        self.placed
            .iter()
            .find_map(|placed| placed.0.as_any().downcast_ref::<A>())
    }
}

/// One activity's joined parameters, erased.
#[derive(Clone)]
struct Placed(Arc<dyn Erased>);

impl PartialEq for Placed {
    fn eq(&self, other: &Self) -> bool {
        self.0.same(&*other.0)
    }
}

impl fmt::Debug for Placed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A query of any type, erased with its equality and its hash, so the answers are a map that a
/// typed query finds without being made into an [`AnyQuery`].
pub(crate) trait Key: Any + fmt::Debug + Send + Sync {
    fn same_query(&self, other: &dyn Key) -> bool;

    fn query_any(&self) -> &dyn Any;

    /// The hash of the query's type and fields.
    fn key_hash(&self) -> u64;
}

impl<Q: Query> Key for Q {
    fn same_query(&self, other: &dyn Key) -> bool {
        other
            .query_any()
            .downcast_ref::<Q>()
            .is_some_and(|other| other == self)
    }

    fn query_any(&self) -> &dyn Any {
        self
    }

    fn key_hash(&self) -> u64 {
        let mut state = DefaultHasher::new();
        TypeId::of::<Q>().hash(&mut state);
        self.hash_query(&mut state);
        state.finish()
    }
}

impl Hash for dyn Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.key_hash());
    }
}

impl PartialEq for dyn Key {
    fn eq(&self, other: &Self) -> bool {
        self.same_query(other)
    }
}

// a query asked is one that parsed from a config's values, which hold no NaN
impl Eq for dyn Key {}

/// A query a binding asks, of any [`Query`] type: the actor's [`Actor::Query`] (a
/// [`Service`](crate::actor::Service) has this one). Read the ones of a type through
/// [`Demand::queries`].
#[derive(Clone)]
pub struct AnyQuery {
    query: Arc<dyn Key>,
    /// The query's [`Key::key_hash`], kept for the maps and to tell most other queries apart.
    hash: u64,
}

impl AnyQuery {
    /// The `AnyQuery` of `query`.
    pub fn new<Q: Query>(query: Q) -> Self {
        let hash = query.key_hash();
        Self {
            query: Arc::new(query),
            hash,
        }
    }

    /// The query, if it is a `Q`.
    pub fn get<Q: Query>(&self) -> Option<&Q> {
        self.query.query_any().downcast_ref()
    }
}

impl PartialEq for AnyQuery {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.query.same_query(&*other.query)
    }
}

impl Eq for AnyQuery {}

impl Hash for AnyQuery {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // as `dyn Key` hashes, so a map of queries finds a typed query
        state.write_u64(self.hash);
    }
}

impl Borrow<dyn Key> for AnyQuery {
    fn borrow(&self) -> &dyn Key {
        &*self.query
    }
}

impl fmt::Debug for AnyQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.query.fmt(f)
    }
}

/// The answer to an [`AnyQuery`], of the query's own answer type: the actor's [`Actor::Answer`].
#[derive(Clone)]
pub struct Answer(Arc<dyn ErasedAnswer>);

impl Answer {
    /// The answer `answer`.
    pub fn new<T: Shape + fmt::Debug + PartialEq + Send + Sync>(answer: T) -> Self {
        Self(Arc::new(answer))
    }

    /// The answer, if it is a `T`.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.as_any().downcast_ref()
    }

    /// The answer as a window sees it. UI thread, where images live.
    pub fn to_value(&self) -> Value {
        self.0.to_value()
    }
}

impl PartialEq for Answer {
    fn eq(&self, other: &Self) -> bool {
        self.0.same(&*other.0)
    }
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Demand<Wants, AnyQuery> {
    /// This demand with `property` read, as a plain read of a window: for a test that states a
    /// demand without a window.
    #[must_use]
    pub fn read(mut self, property: PropertyId) -> Self {
        self.wants = self.wants.read(property, None);
        self
    }

    /// This demand with the rate-driven `property` read every `rate`.
    #[must_use]
    pub fn read_every(mut self, property: PropertyId, rate: Duration) -> Self {
        self.wants = self.wants.read(property, Some(rate));
        self
    }

    /// This demand with `activity` placed.
    #[must_use]
    pub fn place<A: Activity>(mut self, activity: A) -> Self {
        self.wants = self.wants.place(activity);
        self
    }

    /// This demand with the live query `query`, once.
    #[must_use]
    pub fn query<Q: Query>(mut self, query: Q) -> Self {
        let query = AnyQuery::new(query);
        if !self.queries.contains(&query) {
            self.queries.push(query);
        }
        self
    }

    /// Whether a counting window reads `property`, a rate-driven or watched one.
    pub fn reads(&self, property: PropertyId) -> bool {
        self.wants.reads(property)
    }

    /// How often the rate-driven `property` is read ([`Wants::rate`]).
    pub fn rate(&self, property: PropertyId) -> Option<Duration> {
        self.wants.rate(property)
    }

    /// The parameters of activity `A`, joined over every placed element; `None` while none is.
    pub fn placed<A: Activity>(&self) -> Option<&A> {
        self.wants.placed()
    }

    /// The live queries of type `Q`, each once.
    pub fn queries<Q: Query>(&self) -> impl Iterator<Item = &Q> {
        self.queries.iter().filter_map(AnyQuery::get)
    }
}

impl<S: Actor<Query = AnyQuery, Answer = Answer>> Ctx<S> {
    /// Answers `query` with `answer`, of the query's own answer type: published with the state
    /// once the handler has returned, and kept until no binding asks it any more. An equal answer
    /// wakes nobody, and an answer to a query no binding asks is dropped.
    pub fn answer<Q: Query>(&mut self, query: &Q, answer: Q::Answer) {
        self.answer_by(query as &dyn Key, Answer::new(answer), || {
            AnyQuery::new(query.clone())
        });
    }

    /// Fails `query`: its attempt reads `failure`, until an answer comes. The last answer stays,
    /// so a source that failed keeps its text.
    pub fn fail<Q: Query, R: FailureReason>(&mut self, query: &Q, failure: Failure<R>) {
        let failed = crate::actor::failed_of(failure);
        self.fail_by(query as &dyn Key, failed, || AnyQuery::new(query.clone()));
    }

    /// Why `query` fails now; `None` while it doesn't.
    pub fn failure_of<Q: Query, R: FailureReason>(&self, query: &Q) -> Option<Failure<R>> {
        Failure::from_failed(self.failed_by(query as &dyn Key)?)
    }

    /// The answer to `query`; `None` while it has none.
    pub fn answer_of<Q: Query>(&self, query: &Q) -> Option<&Q::Answer> {
        self.answered_by(query as &dyn Key)?.get()
    }
}

impl<T> Snapshot<T, AnyQuery, Answer> {
    /// The answer to `query`; `None` while it has none.
    pub fn answer_of<Q: Query>(&self, query: &Q) -> Option<&Q::Answer> {
        self.answers.get(query as &dyn Key)?.get()
    }

    /// Why `query` fails now; `None` while it doesn't.
    pub fn failure_of<Q: Query, R: FailureReason>(&self, query: &Q) -> Option<Failure<R>> {
        Failure::from_failed(self.query_failures.get(query as &dyn Key)?)
    }
}

/// The answer to the query `Q` that `arguments` stand for, found without making an [`AnyQuery`] of
/// it: what a binding's call of the query returns.
pub(super) fn find<'a, Q: Query>(
    arguments: &[Value],
    window_scale: f32,
    answers: &'a HashMap<AnyQuery, Answer>,
) -> Result<Option<&'a Answer>, super::ArgumentError> {
    let query = Q::parse(arguments, window_scale)?;
    Ok(answers.get(&query as &dyn Key))
}

/// What the counting windows do with a service's globals, as the runtime collects it.
///
/// It holds the properties they read and the pure callbacks their bindings call (rate asks,
/// queries and their attempts, and the probes of placed activities). A call counts once per
/// argument set. [`Definition::demand`](super::Definition::demand) makes the actor's demand of it.
#[derive(Debug, Default)]
pub struct Demanded {
    pub(super) reads: Vec<PropertyId>,
    /// The fields whose `has-…` is read.
    pub(super) presence: Vec<PropertyId>,
    pub(super) calls: Vec<Call>,
    /// The first of `calls` with each hash of a call, so a call counts once at one comparison.
    first: HashMap<u64, usize>,
}

/// A pure callback a counting window's binding calls.
#[derive(Debug, PartialEq)]
pub(super) struct Call {
    pub(super) global: &'static str,
    pub(super) callback: &'static str,
    pub(super) arguments: Vec<Value>,
    /// The scale of the window that calls.
    pub(super) window_scale: f32,
}

impl Demanded {
    /// A counting window reads `property` ([`PropertyDef::read`](super::PropertyDef::read)).
    pub fn read(&mut self, property: PropertyId) {
        if !self.reads.contains(&property) {
            self.reads.push(property);
        }
    }

    /// A counting window reads the `has-…` of the field `property`: the property whose
    /// [`ReadDef`](super::ReadDef) names its field's index, not its own. A read of whether a
    /// value is there asks for the field's default rate only while no binding asks a rate of it.
    pub fn read_presence(&mut self, property: PropertyId) {
        if !self.presence.contains(&property) {
            self.presence.push(property);
        }
    }

    /// A counting window's binding calls the pure callback `callback` of `global`, both as the
    /// definition names them, with the values `arguments`, in a window at `window_scale`.
    pub fn call(
        &mut self,
        global: &'static str,
        callback: &'static str,
        arguments: Vec<Value>,
        window_scale: f32,
    ) {
        let call = Call {
            global,
            callback,
            arguments,
            window_scale,
        };
        let hash = self.first.hasher().hash_one((
            call.global,
            call.callback,
            &call.arguments,
            call.window_scale.to_bits(),
        ));
        let known = match self.first.get(&hash) {
            Some(&at) if same(self.calls.get(at), &call) => true,
            // another call with the hash: rare enough to look through them all
            Some(_) => self.calls.iter().any(|known| same(Some(known), &call)),
            None => false,
        };
        if !known {
            self.first.entry(hash).or_insert(self.calls.len());
            self.calls.push(call);
        }
    }
}

/// Whether `known` is `call`.
fn same(known: Option<&Call>, call: &Call) -> bool {
    #[cfg(test)]
    COMPARED.with(|compared| compared.update(|n| n + 1));
    known == Some(call)
}

#[cfg(test)]
thread_local! {
    /// The calls compared, for the cost test.
    static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erased_values_compare_by_type_and_value() {
        let one = Answer::new(1_u32);
        assert_eq!(one, Answer::new(1_u32));
        assert_ne!(one, Answer::new(2_u32));
        assert_ne!(one, Answer::new(1_i32), "another type");
        assert_eq!(one.get::<u32>(), Some(&1));
        assert_eq!(one.get::<i32>(), None);
        assert_eq!(one.to_value(), Value::Number(1.0));
        assert_eq!(format!("{one:?}"), "1");
    }

    #[test]
    fn a_read_is_kept_once_with_its_latest_rate() {
        let cpu = PropertyId::new("System", 3);
        let wants = Wants::default()
            .read(cpu, Some(Duration::from_secs(2)))
            .read(cpu, Some(Duration::from_secs(1)));
        assert!(wants.reads(cpu));
        assert_eq!(wants.rate(cpu), Some(Duration::from_secs(1)));
        assert!(!wants.reads(PropertyId::new("System", 4)));
        assert_eq!(wants.rate(PropertyId::new("Other", 3)), None);
        let watched = Wants::default().read(cpu, None);
        assert!(watched.reads(cpu));
        assert_eq!(watched.rate(cpu), None);
        assert_eq!(watched, Wants::default().read(cpu, None));
        assert_ne!(watched, wants);
    }

    #[test]
    fn a_call_and_a_read_count_once() {
        let mut demanded = Demanded::default();
        let cpu = PropertyId::new("System", 3);
        demanded.read(cpu);
        demanded.read(cpu);
        demanded.call("System", "sensors", vec![Value::from("cpu")], 1.0);
        demanded.call("System", "sensors", vec![Value::from("cpu")], 1.0);
        demanded.call("System", "sensors", vec![Value::from("gpu")], 1.0);
        assert_eq!(demanded.reads.len(), 1);
        assert_eq!(demanded.calls.len(), 2);
    }

    #[test]
    fn many_calls_count_once_at_one_comparison_each() {
        const SETS: usize = 200;
        let mut demanded = Demanded::default();
        let row = |at: usize| vec![Value::from(format!("row {at}"))];
        COMPARED.with(|compared| compared.set(0));
        // two windows ask each row
        for _ in 0..2 {
            for at in 0..SETS {
                demanded.call("Sample", "lookup", row(at), 1.0);
            }
        }
        assert_eq!(demanded.calls.len(), SETS);
        let compared = COMPARED.with(std::cell::Cell::get);
        assert!(
            compared <= SETS + SETS / 10,
            "{compared} comparisons for {} calls",
            2 * SETS
        );
        assert_eq!(
            demanded.calls.first().map(|call| &call.arguments),
            Some(&row(0)),
            "in the order called"
        );
    }
}
