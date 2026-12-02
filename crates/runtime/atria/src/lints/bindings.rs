//! The bindings and lists rules.

use super::view::{Config, Literal};
use super::{Group, Rule, Sink};

pub(crate) const BOUND_ASSIGNED: Rule = Rule {
    name: "bound-assigned",
    group: Group::Bindings,
    summary: "An assignment removes the binding of a property that depends on others.",
    software_renderer: false,
    run: bound_assigned,
};

/// An assignment that removes a binding that depends on other properties.
fn bound_assigned(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for code in element.codes() {
            for assign in &code.assigns {
                let Some(removed) = assign.removes.as_ref().filter(|removed| removed.follows)
                else {
                    continue;
                };
                let bound = removed
                    .at
                    .map(|at| format!(" at line {}", at.place.line))
                    .unwrap_or_default();
                out.warning_declared(
                    assign.at.or(code.at),
                    removed.at,
                    format!(
                        "assigning `{}` removes its binding{bound}, which stops it following what it \
                         depends on",
                        assign.name
                    ),
                    "keep the changing value in a property of its own, or bind with `<=>`; a \
                     binding meant to hold only until the first assignment is fine: silence it \
                     with `// atria: allow(bound-assigned)` here or on the declaration"
                        .to_owned(),
                );
            }
        }
    }
}

pub(crate) const LIST_FIELD_UNKNOWN: Rule = Rule {
    name: "list-field-unknown",
    group: Group::Bindings,
    summary: "A literal field name of a `Lists` condition or `field` argument that the row type does not have matches nothing.",
    software_renderer: false,
    run: list_field_unknown,
};

/// A literal field name of a `Lists` callback's conditions or `field` argument that the row type
/// doesn't have: it would match nothing. A name built at run time is skipped.
fn list_field_unknown(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for code in element.codes() {
            for (used, row) in code
                .uses
                .iter()
                .filter_map(|used| Some((used, used.row.as_ref()?)))
            {
                let named = used.args.iter().flat_map(|arg| match arg.name.as_str() {
                    "field" => arg
                        .literal
                        .as_ref()
                        .and_then(Literal::text)
                        .map(str::to_owned)
                        .into_iter()
                        .collect(),
                    "conditions" => arg.fields.clone(),
                    _ => Vec::new(),
                });
                for field in named {
                    if !row.fields.contains(&field.replace('_', "-")) {
                        out.warning(
                            used.at.or(code.at),
                            format!(
                                "`{field}` is not a field of `{}`, so this matches nothing",
                                row.name
                            ),
                            format!("the fields are {}", row.fields.join(", ")),
                        );
                    }
                }
            }
        }
    }
}
