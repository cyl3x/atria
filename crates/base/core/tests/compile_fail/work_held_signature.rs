#![allow(unused_imports, reason = "a refused block is dropped, and its imports go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::{Project, View, service};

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

#[service(state = (), view = ProbeView)]
impl Probe {
    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.held_with("lease", "DP-1", 6500_u32, Self::lease, Self::release);
        work
    }
}

impl Probe {
    // the params come by reference
    fn lease(&mut self, _output: &&str, _gamma: u32, _ctx: &mut Ctx<Self>) {}

    fn release(&mut self, _output: &&str, _ctx: &mut Ctx<Self>) {}
}

fn main() {}
