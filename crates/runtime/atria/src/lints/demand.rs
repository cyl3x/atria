//! The demand rules.

use super::{Group, Rule, pending};

pub(crate) const ACTIVITY_MISSING: Rule = Rule {
    name: "activity-missing",
    group: Group::Demand,
    summary: "A list that is filled only while a window places an element stays empty: no window places it.",
    software_renderer: false,
    run: pending,
};

pub(crate) const ACTIVITY_OUTSIDE_LOGIC: Rule = Rule {
    name: "activity-outside-logic",
    group: Group::Demand,
    summary: "A server or an agent is placed in a window that is not a `Logic` window and stops when that window hides.",
    software_renderer: false,
    run: pending,
};

pub(crate) const QUERY_IN_HANDLER: Rule = Rule {
    name: "query-in-handler",
    group: Group::Demand,
    summary: "A query is made in a handler, which runs once and never receives the answer.",
    software_renderer: false,
    run: pending,
};
