//! What the windows need of a service: [`Needs`], what [`Service::subscriptions`] is given. A
//! field of the view a window reads is needed as [`Need::Shown`], or [`Need::Every`] a rate for
//! one that is rate-driven; the accessors are generated per view (`needs.keyboards()`), so
//! autocomplete lists what can be needed.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

use super::{Demand, DemandOf, Service};
use crate::definition::{Activity, AnyQuery, PropertyId, Query, View, Wants};

/// How much a field of a view is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// No window reads it.
    No,
    /// A window shows it.
    Shown,
    /// A window shows a rate-driven field and wants it refreshed this often.
    Every(Duration),
}

impl Need {
    /// How much `property` is needed by `demand`.
    #[must_use]
    pub fn of(demand: &Demand<Wants, AnyQuery>, property: PropertyId) -> Self {
        match demand.rate(property) {
            Some(rate) => Self::Every(rate),
            None if demand.reads(property) => Self::Shown,
            None => Self::No,
        }
    }

    /// Whether a window needs it at all.
    #[must_use]
    pub const fn is_wanted(self) -> bool {
        !matches!(self, Self::No)
    }
}

/// The accessors of one view's fields, derived with the view (`#[derive(View)]`): `Needs`
/// dereferences to it.
pub trait ViewNeeds {
    /// The accessors over `demand`.
    fn over(demand: Arc<Demand<Wants, AnyQuery>>) -> Self;
}

/// The accessors of a view with no fields to need.
#[derive(Debug, Clone, Copy)]
pub struct NoNeeds;

impl ViewNeeds for NoNeeds {
    fn over(_demand: Arc<Demand<Wants, AnyQuery>>) -> Self {
        Self
    }
}

/// What the windows need of the service `S` now: which fields of its view they show
/// (`needs.keyboards()`, from the view's derive), the live arguments of its queries
/// ([`asked`](Self::asked)) and the activities placed ([`placed`](Self::placed)).
///
/// Needs decide what runs, never what a service sends: a service publishes when its state changes
/// and answers a query when it has the answer; the runtime delivers only what windows read.
pub struct Needs<S: Service> {
    demand: Arc<DemandOf<S>>,
    view: <S::View as View>::Needs,
}

impl<S: Service> Needs<S> {
    pub(crate) fn new(demand: Arc<DemandOf<S>>) -> Self {
        let view = <<S::View as View>::Needs as ViewNeeds>::over(Arc::clone(&demand));
        Self { demand, view }
    }

    /// The live arguments of the query `Q`, each once.
    pub fn asked<Q: Query>(&self) -> impl Iterator<Item = &Q> {
        self.demand.queries::<Q>()
    }

    /// The parameters of the activity `A`, joined over every placed element; `None` while none is.
    pub fn placed<A: Activity>(&self) -> Option<&A> {
        self.demand.placed()
    }

    /// For a test: these needs with `property` shown.
    #[must_use]
    pub fn showing(self, property: PropertyId) -> Self {
        self.changed(|demand| demand.read(property))
    }

    /// For a test: these needs with the rate-driven `property` shown every `rate`.
    #[must_use]
    pub fn showing_every(self, property: PropertyId, rate: Duration) -> Self {
        self.changed(|demand| demand.read_every(property, rate))
    }

    /// For a test: these needs with `activity` placed.
    #[must_use]
    pub fn placing<A: Activity>(self, activity: A) -> Self {
        self.changed(|demand| demand.place(activity))
    }

    /// For a test: these needs with the live query `query`.
    #[must_use]
    pub fn asking<Q: Query>(self, query: Q) -> Self {
        self.changed(|demand| demand.query(query))
    }

    fn changed(self, change: impl FnOnce(DemandOf<S>) -> DemandOf<S>) -> Self {
        Self::new(Arc::new(change((*self.demand).clone())))
    }

    /// The demand as the runtime holds it, for the services that read it by the old names.
    #[doc(hidden)]
    pub fn raw(&self) -> &DemandOf<S> {
        &self.demand
    }
}

impl<S: Service> Default for Needs<S> {
    fn default() -> Self {
        Self::new(Arc::new(DemandOf::<S>::default()))
    }
}

impl<S: Service> Deref for Needs<S> {
    type Target = <S::View as View>::Needs;

    fn deref(&self) -> &Self::Target {
        &self.view
    }
}

impl<S: Service> fmt::Debug for Needs<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.demand.fmt(f)
    }
}
