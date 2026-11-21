#![allow(unused_imports, reason = "a refused block is dropped, and its imports go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::{Project, Query, View, service};

/// A view.
#[derive(Default, PartialEq, View)]
#[view(global = "Probe")]
struct ProbeView {
    /// A number.
    count: u32,
}

impl Project<()> for ProbeView {
    fn project((): &(), (): &()) -> Self {
        Self::default()
    }
}

/// A query the actor answers, listed as a function.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
struct Shout {
    /// What to shout.
    text: String,
}

struct Probe;

#[service(state = (), view = ProbeView, functions(Shout))]
impl Probe {
    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }
}

fn main() {}
