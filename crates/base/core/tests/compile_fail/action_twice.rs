#![allow(unused_imports, reason = "a refused block is dropped, and its imports go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, DemandOf, Work};
use atria_core::definition::{Action, Project, View, service};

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

/// Reads again.
#[derive(Action)]
#[action(command)]
struct Rescan;

struct Probe;

#[service(state = (), view = ProbeView)]
impl Probe {
    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }

    #[action]
    fn rescan(&mut self, _: Rescan) {}

    #[action]
    async fn rescan_again(&mut self, _: Rescan) {}
}

fn main() {}
