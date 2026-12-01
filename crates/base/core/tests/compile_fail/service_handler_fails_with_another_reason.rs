#![allow(unused_imports, dead_code, reason = "a refused item is dropped, and its imports go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, Service, Surface, Done};
use atria_core::definition::{Action, FailureReason, Project, Shape, View};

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

/// Starts it.
#[derive(Action)]
#[action(command, target = id, attempt)]
struct Start {
    /// The item.
    id: String,
}

/// Why a call of the probe failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Shape, FailureReason)]
enum ProbeFailureReason {
    /// It didn't work.
    #[default]
    Failed,
    /// The service isn't there.
    Unavailable,
    /// It isn't there.
    NotFound,
    /// Not allowed.
    NotAllowed,
    /// It took too long.
    TimedOut,
    /// The arguments are no good.
    Invalid,
}

/// Why a call of the probe failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Shape, FailureReason)]
enum OtherFailureReason {
    /// It didn't work.
    #[default]
    Failed,
    /// The service isn't there.
    Unavailable,
    /// It isn't there.
    NotFound,
    /// Not allowed.
    NotAllowed,
    /// It took too long.
    TimedOut,
    /// The arguments are no good.
    Invalid,
}

struct Probe;

impl Service for Probe {
    const NAME: &'static str = "probe";
    type Config = ();
    type State = ();
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<ProbeView>()
            .failure::<ProbeFailureReason>()
            .action(Self::start_it);
    }

    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }
}

impl Probe {
    fn start_it(&mut self, _: Start) -> Done<OtherFailureReason> {
        Ok(())
    }
}

fn main() {}
