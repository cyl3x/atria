#![allow(unused_imports, reason = "a refused block is dropped, and its imports go unused")]

use std::convert::Infallible;
use std::time::Duration;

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
        work.every("tick", Duration::from_secs(1), Self::tick);
        work
    }
}

impl Probe {
    // a timer's handler takes no value
    fn tick(&mut self, _count: u32, _ctx: &mut Ctx<Self>) {}
}

fn main() {}
