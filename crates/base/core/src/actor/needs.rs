//! What the windows need of a service: [`Needs`], what [`Service::work`](super::Service::work)
//! is given, and `ctx.needs()` in a handler and in `start`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::{Actor, Demand, DemandOf};
use crate::definition::{Activity, AnyQuery, PropertyId, Query, Wants};

/// What the windows need of the service `S` now, over every global it has.
///
/// The fields they show, the live arguments of its queries and the activities placed, as of the
/// last reconcile: [`Service::work`](super::Service::work) is given them, and a handler or `start`
/// reads them with [`Ctx::needs`](super::Ctx::needs). A hidden window needs nothing, and an event
/// is no need. Needs decide what runs, never what a service sends.
pub struct Needs<S: Actor> {
    pub(super) demand: Arc<DemandOf<S>>,
}

impl<S: Actor> Needs<S> {
    pub(super) const fn new(demand: Arc<DemandOf<S>>) -> Self {
        Self { demand }
    }

    /// The joined wishes, for an actor with a `Wants` type of its own.
    #[must_use]
    pub fn wants(&self) -> &S::Wants {
        &self.demand.wants
    }
}

impl<S: Actor<Wants = Wants, Query = AnyQuery>> Needs<S> {
    /// Whether a window shows `field`, a `watched` or `rate` field of a view (`View::FIELD`); a
    /// field that is `from` another counts for that one.
    #[must_use]
    pub fn reads(&self, field: PropertyId) -> bool {
        self.demand.reads(field)
    }

    /// How often the rate-driven `field` is read: the shortest interval a window asks, the
    /// field's default for a plain read. `None` for a field that is only watched, or that no
    /// window shows.
    #[must_use]
    pub fn rate(&self, field: PropertyId) -> Option<Duration> {
        self.demand.rate(field)
    }

    /// The live arguments of the query `Q`, each once.
    pub fn queries<Q: Query>(&self) -> impl Iterator<Item = &Q> {
        self.demand.queries::<Q>()
    }

    /// The parameters of the activity `A`, joined over every placed element; `None` while none is.
    #[must_use]
    pub fn placed<A: Activity>(&self) -> Option<&A> {
        self.demand.placed()
    }

    /// For a test: these needs with `field` shown.
    #[must_use]
    pub fn read(self, field: PropertyId) -> Self {
        self.changed(|demand| demand.read(field))
    }

    /// For a test: these needs with the rate-driven `field` shown every `rate`.
    #[must_use]
    pub fn read_every(self, field: PropertyId, rate: Duration) -> Self {
        self.changed(|demand| demand.read_every(field, rate))
    }

    /// For a test: these needs with the live query `query`.
    #[must_use]
    pub fn query<Q: Query>(self, query: Q) -> Self {
        self.changed(|demand| demand.query(query))
    }

    /// For a test: these needs with `activity` placed.
    #[must_use]
    pub fn place<A: Activity>(self, activity: A) -> Self {
        self.changed(|demand| demand.place(activity))
    }

    fn changed(
        self,
        change: impl FnOnce(Demand<Wants, AnyQuery>) -> Demand<Wants, AnyQuery>,
    ) -> Self {
        Self::new(Arc::new(change((*self.demand).clone())))
    }
}

impl<S: Actor> Default for Needs<S> {
    fn default() -> Self {
        Self::new(Arc::default())
    }
}

impl<S: Actor> fmt::Debug for Needs<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Needs").finish_non_exhaustive()
    }
}
