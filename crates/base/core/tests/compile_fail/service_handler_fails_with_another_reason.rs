#![allow(unused_imports, dead_code, reason = "a refused block is dropped, and its items go unused")]

use std::convert::Infallible;

use atria_core::actor::{Ctx, DemandOf, Done, Work};
use atria_core::definition::{Action, FailureReason, Project, Query, Shape, View, service};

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

/// Another service's reasons.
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

/// Starts it.
#[derive(Action)]
#[action(command, target = id, attempt)]
struct Start {
    /// The item.
    id: String,
}

struct Probe;

#[service(state = (), view = ProbeView, failure = ProbeFailureReason)]
impl Probe {
    async fn start((): &(), _ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        Ok(Self)
    }

    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        Work::new()
    }

    #[action]
    fn start_it(&mut self, _: Start) -> Done<OtherFailureReason> {
        Ok(())
    }

}

fn main() {}
