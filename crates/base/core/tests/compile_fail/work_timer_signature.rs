#![allow(unused_imports, dead_code, reason = "a refused item is dropped, and its imports go unused")]

use std::convert::Infallible;
use std::time::Duration;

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
        work.every("tick", Duration::from_secs(1), Self::tick);
        work
    }
}

impl Probe {
    // a timer's handler takes no value
    fn tick(&mut self, _count: u32, _ctx: &mut Ctx<Self>) {}
}

fn main() {}
