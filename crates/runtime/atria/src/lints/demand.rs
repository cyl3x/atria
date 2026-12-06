//! The demand rules.

use atria_core::definition::{Callable as Declared, QueryDef};

use super::view::{Code, CodeKind, Component, Config, Use, UseKind, WindowKind};
use super::{Group, Renderers, Rule, Sink};

pub(crate) const ACTIVITY_MISSING: Rule = Rule {
    name: "activity-missing",
    group: Group::Demand,
    summary: "A list that is filled only while a window places an element stays empty: no window places it.",
    renderers: Renderers::Both,
    run: activity_missing,
};

/// A read of what only an activity fills, while no window of the config places the activity's
/// element: the property stays empty.
fn activity_missing(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for code in &element.codes {
            for used in code.uses.iter().filter(|used| used.kind == UseKind::Read) {
                let Some(activity) = config
                    .global(&used.global)
                    .and_then(|definition| {
                        definition
                            .properties
                            .iter()
                            .find(|property| property.name == used.name)
                    })
                    .and_then(|property| property.activity)
                else {
                    continue;
                };
                if config.placed.contains(activity) {
                    continue;
                }
                let logic = config
                    .tables
                    .element(activity)
                    .is_some_and(|element| element.logic_only);
                let place = if logic {
                    format!("place `{activity} {{}}` in a `Logic` window")
                } else {
                    format!("place `{activity} {{}}` in the window that shows it")
                };
                out.warning(
                    code.at,
                    format!(
                        "`{}.{}` stays empty without a `{activity}`",
                        used.global, used.name
                    ),
                )
                .help(place);
            }
        }
    }
}

pub(crate) const ACTIVITY_OUTSIDE_LOGIC: Rule = Rule {
    name: "activity-outside-logic",
    group: Group::Demand,
    summary: "A server or an agent is placed in a window that is not a `Logic` window and stops when that window hides.",
    renderers: Renderers::Both,
    run: activity_outside_logic,
};

/// A server or an agent (`#[activity(logic)]`) placed in a window that isn't a `Logic`: a hidden
/// layer window counts nothing, so it acts only while the window is shown, and an `if` around it
/// doesn't update while hidden.
fn activity_outside_logic(config: &Config<'_>, out: &mut Sink<'_>) {
    for window in config
        .windows
        .iter()
        .filter(|window| window.kind != WindowKind::Logic)
    {
        for reached in &window.reached {
            for element in config.elements_of(reached.component) {
                let Some((name, true)) = config.activity_of(element) else {
                    continue;
                };
                out.warning(
                    element.at,
                    format!(
                        "`{name}` acts only while window `{}` is shown",
                        config.window_name(window)
                    ),
                )
                .help(format!(
                    "move `{name} {{}}` into a window that inherits `Logic`"
                ));
            }
        }
    }
}

pub(crate) const QUERY_IN_HANDLER: Rule = Rule {
    name: "query-in-handler",
    group: Group::Demand,
    summary: "A query is made in a handler, directly or through a property only handlers read, and gives its pending value.",
    renderers: Renderers::Both,
    run: query_in_handler,
};

/// A query called inside a handler, a `changed` handler or `init`: its answer arrives later, so
/// the call gives the pending value, and the service hears nothing once the code has run. A
/// private property bound to a query, directly or through other properties, that only handlers
/// read is the same call: a binding runs when something reads it.
fn query_in_handler(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for code in element.handlers() {
            for used in code
                .uses
                .iter()
                .filter(|used| used.kind == UseKind::Callback)
            {
                let Some(query) = query_of(config, used) else {
                    continue;
                };
                let (global, name) = (&used.global, &used.name);
                out.warning(
                    used.at,
                    format!("`{global}.{name}` is a query called in a handler"),
                )
                .note(
                    "a query answers later: in a handler it gives the pending value, and the \
                     service stops hearing of it when the handler returns",
                )
                .help(format!(
                    "bind `{global}.{}(…)` to a property and read the property in the handler",
                    query.name
                ));
            }
        }
    }
    for component in &config.components {
        for code in handler_only_queries(config, component) {
            let name = &code.name;
            out.warning(
                code.at,
                format!("`{name}` follows a query and only handlers read it"),
            )
            .note(
                "a binding runs when something reads it, so the first handler gets the \
                     query's pending value",
            )
            .help(format!(
                "show `{name}` in the window as well, or handle `changed {name}`"
            ));
        }
    }
}

/// The query `used` calls. An action's attempt answers from the table at once, so reading it is
/// fine.
fn query_of<'d>(config: &Config<'d>, used: &Use) -> Option<&'d QueryDef> {
    match config.global(&used.global)?.callable(&used.name)? {
        Declared::Query(query) | Declared::QueryAttempt(query) => Some(query),
        _ => None,
    }
}

/// The bindings of `component`'s private properties that follow a query, directly or through
/// other such properties, and that only handlers read. A property with a `changed` handler of its
/// own is kept evaluated by it; a read in a binding, a condition or a model, or through `<=>`,
/// shows it.
fn handler_only_queries<'c>(config: &'c Config<'_>, component: &Component) -> Vec<&'c Code> {
    let elements = component.elements.clone();
    let candidates: Vec<(usize, &Code)> = elements
        .clone()
        .filter_map(|index| Some((index, config.element(index)?)))
        .flat_map(|(index, element)| {
            element
                .dependencies()
                .filter(|code| {
                    code.kind == CodeKind::Binding
                        && !code.two_way
                        && element.private.contains(&code.name)
                })
                .map(move |code| (index, code))
        })
        .collect();
    let (mut backed, mut rest): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|(_, code)| {
        code.uses
            .iter()
            .any(|used| query_of(config, used).is_some())
    });
    loop {
        let (more, others): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(_, code)| {
            backed.iter().any(|(index, via)| {
                code.refs
                    .iter()
                    .any(|read| !read.linked && read.names(*index, &via.name))
            })
        });
        rest = others;
        if more.is_empty() {
            break;
        }
        backed.extend(more);
    }
    backed
        .into_iter()
        .filter(|(index, code)| {
            let has_changed = config.element(*index).is_some_and(|element| {
                element
                    .codes
                    .iter()
                    .any(|each| each.kind == CodeKind::Changed && each.name == code.name)
            });
            let mut readers = elements
                .clone()
                .filter_map(|each| config.element(each))
                .flat_map(|element| &element.codes)
                .filter(|reader| {
                    reader
                        .refs
                        .iter()
                        .any(|read| read.names(*index, &code.name))
                })
                .peekable();
            !has_changed
                && readers.peek().is_some()
                && readers.all(|reader| {
                    matches!(
                        reader.kind,
                        CodeKind::Handler | CodeKind::Changed | CodeKind::Init
                    ) && !reader
                        .refs
                        .iter()
                        .any(|read| read.linked && read.names(*index, &code.name))
                })
        })
        .map(|(_, code)| code)
        .collect()
}

pub(crate) const ACTION_ARGUMENT_REFUSED: Rule = Rule {
    name: "action-argument-refused",
    group: Group::Demand,
    summary: "An action is called with literal arguments its definition refuses, so the call does nothing.",
    renderers: Renderers::Both,
    run: action_argument_refused,
};

/// The longest parser error the label shows whole.
const SHOWN: usize = 80;

/// A call of an action whose arguments are all literals that its definition's `parse` refuses.
/// `parse` fails only on the arguments; the activation token is stored, never checked. An action
/// with a window point is skipped: the window moves the point before `parse` sees it.
fn action_argument_refused(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for code in &element.codes {
            for used in code
                .uses
                .iter()
                .filter(|used| used.kind == UseKind::Callback)
            {
                let Some(Declared::Action(action)) = config
                    .global(&used.global)
                    .and_then(|definition| definition.callable(&used.name))
                else {
                    continue;
                };
                let values: Option<Vec<_>> =
                    used.args.iter().map(|arg| arg.value.clone()).collect();
                let Some(values) = values.filter(|_| !action.window_point) else {
                    continue;
                };
                let Err(error) = action.parse(&values, None) else {
                    continue;
                };
                let error = error.to_string();
                let first = error.lines().next().unwrap_or_default();
                let mut label: String = first.chars().take(SHOWN).collect();
                if first.chars().count() > SHOWN {
                    label.push('…');
                }
                let (global, name) = (&used.global, &used.name);
                out.warning(
                    used.at,
                    format!("`{global}.{name}` refuses these arguments"),
                )
                .label(used.at, label)
                .help(format!(
                    "pass what `{global}.{name}` takes; its page in the library reference lists it"
                ));
            }
        }
    }
}
