//! The events rules.

use super::{Group, Rule, pending};

pub(crate) const EVENT_UNKNOWN: Rule = Rule {
    name: "event-unknown",
    group: Group::Events,
    summary: "A callback is spelled almost like an event of a global but is none of its events, so no service calls it.",
    software_renderer: false,
    run: pending,
};

pub(crate) const EVENT_SIGNATURE: Rule = Rule {
    name: "event-signature",
    group: Group::Events,
    summary: "An event is declared with other argument types than the service passes.",
    software_renderer: false,
    run: pending,
};
