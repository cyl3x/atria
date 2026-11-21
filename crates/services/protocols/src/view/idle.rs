//! The `Idle` global: whether the user has been idle for a timeout a binding asks about.

use std::time::Duration;

use atria_core::UnavailableReason;
use atria_core::definition::{Project, Query, View};

use crate::ProtocolsState;

/// Whether the user has been idle, on any compositor with `ext-idle-notify-v1`, from the
/// protocols service.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(
    global = "Idle",
    availability,
    available_doc = "Whether the service reaches the compositor and the compositor has `ext-idle-notify-v1` and a seat to watch; `availability` is `not-supported` when it hasn't. `idle-for` is false while it isn't."
)]
pub struct IdleView {}

impl Project<ProtocolsState> for IdleView {
    fn project(_state: &ProtocolsState, (): &()) -> Self {
        Self {}
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        super::needs_protocol(state.idle.supported)
    }
}

/// Whether the user has had no keyboard or pointer input, and nothing inhibiting idle (a video
/// playing), for `timeout`: true from that long after the last input until the next input,
/// false before the compositor reports it, while the compositor lacks the protocol, and for a
/// timeout of 0. Write the call first, as `Idle.idle-for(2min) && !inhibited`: after an `||` or
/// `&&` that skips it, it doesn't watch the timeout.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = bool)]
pub struct IdleFor {
    /// How long without input.
    pub timeout: Duration,
}
