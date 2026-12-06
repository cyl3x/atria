//! The bindings and lists rules.

use super::view::{Config, Literal};
use super::{Group, Renderers, Rule, Sink};
use crate::services::lists::compile_pattern;

pub(crate) const BOUND_ASSIGNED: Rule = Rule {
    name: "bound-assigned",
    group: Group::Bindings,
    summary: "An assignment, the config's or a component's to its own property, removes the binding of a property that depends on others.",
    renderers: Renderers::Both,
    run: bound_assigned,
};

/// An assignment that removes a binding that depends on other properties: the config's own, or
/// that of a component to a property its instance binds (a `CheckBox` toggling `checked`). An
/// instance whose `enabled` is the constant `false` runs no handler, and is skipped.
fn bound_assigned(config: &Config<'_>, out: &mut Sink<'_>) {
    for (index, element) in config.elements.iter().enumerate() {
        let disabled = config
            .chain(index)
            .find_map(|each| config.element(each)?.binding("enabled"))
            .and_then(|code| code.literal.as_ref())
            .is_some_and(Literal::is_false);
        for code in element
            .codes
            .iter()
            .filter(|code| code.follows && !disabled)
        {
            let Some(component) = config
                .bases(index)
                .find(|base| config.assigns_itself(base, index, &code.name))
            else {
                continue;
            };
            out.warning(
                code.at,
                format!(
                    "`{}` assigns `{}` itself, which removes this binding",
                    component.name, code.name
                ),
            )
            .note(format!(
                "`{}` then stops following what the binding depends on",
                code.name
            ))
            .help("bind with `<=>`, or show the value with an `in` property and act in a handler");
        }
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
    renderers: Renderers::Both,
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

pub(crate) const LIST_PATTERN_INVALID: Rule = Rule {
    name: "list-pattern-invalid",
    group: Group::Bindings,
    summary: "A literal pattern of a `Lists.matches` condition that is not a regular expression matches nothing.",
    renderers: Renderers::Both,
    run: list_pattern_invalid,
};

/// The longest pattern the message quotes whole.
const QUOTED: usize = 30;

/// A literal pattern of a `Lists.matches` condition that the service's compile refuses: it would
/// match nothing. A pattern built at run time is skipped.
fn list_pattern_invalid(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for code in &element.codes {
            for pattern in code
                .uses
                .iter()
                .flat_map(|used| &used.args)
                .flat_map(|arg| &arg.patterns)
            {
                let Err(error) = compile_pattern(&pattern.text) else {
                    continue;
                };
                let mut shown: String = pattern.text.chars().take(QUOTED).collect();
                if pattern.text.chars().count() > QUOTED {
                    shown.push('…');
                }
                out.warning(pattern.at, format!("the pattern `{shown}` doesn't compile"))
                    .label(pattern.at, "matches nothing")
                    .note(error.to_string().lines().next().unwrap_or_default())
                    .help("fix the regular expression");
            }
        }
    }
}
