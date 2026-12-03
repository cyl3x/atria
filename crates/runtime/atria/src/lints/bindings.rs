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
        for code in &element.codes {
            for assign in &code.assigns {
                let Some(removed) = assign.removes.as_ref().filter(|removed| removed.follows)
                else {
                    continue;
                };
                out.warning(
                    assign.at,
                    format!("assigning `{}` removes its binding", assign.name),
                )
                .label(removed.at, "the binding it removes")
                .note(format!(
                    "`{}` then stops following what the binding depends on",
                    assign.name
                ))
                .help("keep the changing value in a property of its own, or bind with `<=>`")
                .declared(removed.at);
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
        for code in &element.codes {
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
                            used.at,
                            format!("`{field}` is not a field of `{}`", row.name),
                        )
                        .label(used.at, "matches nothing")
                        .help(format!(
                            "use one of {}",
                            row.fields
                                .iter()
                                .map(|field| format!("`{field}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                }
            }
        }
    }
}
