#![allow(unused_imports, dead_code, reason = "a refused item is dropped, and its imports go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, Service, Surface, Needs, Work};
use atria_core::definition::{Project, View};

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

struct Probe;

impl Service for Probe {
    const NAME: &'static str = "probe";
    type Config = ();
    type State = ();
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface.global::<ProbeView>();
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }

    fn work(&self, _needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.hold_with("lease", 6500_u32, Self::lease, Self::release);
        work
    }
}

impl Probe {
    // the params come by reference
    fn lease(&mut self, _gamma: u32, _ctx: &mut Ctx<Self>) {}

    fn release(&mut self, _ctx: &mut Ctx<Self>) {}
}

fn main() {}
