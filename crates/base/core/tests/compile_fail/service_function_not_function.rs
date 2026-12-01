#![allow(unused_imports, dead_code, reason = "a refused item is dropped, and its imports go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, Service, Surface};
use atria_core::definition::{Project, Query, View};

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

impl Service for Probe {
    const NAME: &'static str = "probe";
    type Config = ();
    type State = ();
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface.global::<ProbeView>().function::<Shout, _>();
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }
}

fn main() {}
