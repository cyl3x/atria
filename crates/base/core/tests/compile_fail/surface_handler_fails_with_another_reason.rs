#![allow(unused_imports, dead_code, reason = "a refused block is dropped, and its items go unused")]

use std::convert::Infallible;
use std::future::{Future, ready};

use atria_core::actor::{Ctx, Done, Service, Surface};
use atria_core::definition::{Action, FailureReason, Project, Query, Shape, View};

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

/// Looks.
#[derive(Clone, PartialEq, Debug, Query)]
#[query(answer = u32, attempt)]
struct Look {
    /// Which.
    id: String,
}

struct Probe;

impl Service for Probe {
    const NAME: &'static str = "probe";
    type Config = ();
    type State = ();
    type Error = Infallible;
    type View = ProbeView;

    fn surface(surface: &mut Surface<Self>) {
        surface.global::<ProbeView>().failure::<ProbeFailureReason>().action(Self::start_it);
    }

    fn start((): &(), _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
        ready(Ok(Self))
    }
}

impl Probe {
    fn start_it(&mut self, _: Start, _ctx: &mut Ctx<Self>) -> Done<OtherFailureReason> {
        Ok(())
    }
}

fn main() {}
