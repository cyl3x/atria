//! The bindings and lists rules.

use super::{Group, Rule, pending};

pub(crate) const BOUND_ASSIGNED: Rule = Rule {
    name: "bound-assigned",
    group: Group::Bindings,
    summary: "An assignment removes the binding of a property that depends on others.",
    software_renderer: false,
    run: pending,
};

pub(crate) const LIST_FIELD_UNKNOWN: Rule = Rule {
    name: "list-field-unknown",
    group: Group::Bindings,
    summary: "A literal field name of a `Lists` condition or `field` argument that the row type does not have matches nothing.",
    software_renderer: false,
    run: pending,
};
