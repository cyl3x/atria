//! What a surface refuses that the compiler can't see.

use std::convert::Infallible;
use std::future::{Future, ready};

use atria_core::actor::{Ctx, Service, Surface};
use atria_core::definition::{Action, GeneratedError, Service as _, check_generated};

/// Sent by name.
#[derive(Debug, Action)]
#[action(command)]
struct Ping;

#[derive(Debug)]
struct Twice;

impl Twice {
    fn first(&mut self, _: Ping) {}

    fn second(&mut self, _: Ping) {}
}

impl Service for Twice {
    const NAME: &'static str = "twice";
    type Config = ();
    type State = ();
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface.internal(Self::first).internal(Self::second);
    }

    fn start((): &(), _ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
        ready(Ok(Self))
    }
}

#[test]
fn an_action_with_two_handlers_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let refused = check_generated(&Twice::definition(), dir.path());
    assert!(
        matches!(&refused, Err(GeneratedError::TwoHandlers { actions, .. }) if actions == &["Ping"]),
        "{refused:?}"
    );
}
