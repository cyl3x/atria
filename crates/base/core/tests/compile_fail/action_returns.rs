#![allow(unused_imports, dead_code, reason = "a refused item is dropped, and its imports go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, Service, Surface};
use atria_core::definition::{Action, Project, View};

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

impl Service for Probe {
    const NAME: &'static str = "probe";
    type Config = ();
    type State = ();
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface.global::<ProbeView>().action(Self::rescan);
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }
}

impl Probe {
    fn rescan(&mut self, _: Rescan) -> bool {
        true
    }
}

fn main() {}
