//! The demand rules.

use atria_core::definition::Callable as Declared;

use super::view::{Config, UseKind, WindowKind};
use super::{Group, Rule, Sink};

pub(crate) const ACTIVITY_MISSING: Rule = Rule {
    name: "activity-missing",
    group: Group::Demand,
    summary: "A list that is filled only while a window places an element stays empty: no window places it.",
    software_renderer: false,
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
                        "`{}.{}` stays empty: no window places `{activity}`",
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
    software_renderer: false,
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
                        "`{name}` acts only while window `{}` is shown: a server or an agent \
                         belongs in a `Logic` window",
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
    summary: "A query is made in a handler, which runs once and never receives the answer.",
    software_renderer: false,
    run: query_in_handler,
};

/// A query called inside a handler, a `changed` handler or `init`: its answer arrives later, so
/// the call gives the pending value, and the service hears nothing once the code has run.
fn query_in_handler(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for code in element.handlers() {
            for used in code
                .uses
                .iter()
                .filter(|used| used.kind == UseKind::Callback)
            {
                // an action's attempt answers from the table at once, so reading it is fine
                let Some(Declared::Query(query) | Declared::QueryAttempt(query)) = config
                    .global(&used.global)
                    .and_then(|definition| definition.callable(&used.name))
                else {
                    continue;
                };
                let (global, name) = (&used.global, &used.name);
                out.warning(
                    used.at,
                    format!(
                        "`{global}.{name}` is a query, whose answer arrives later: in a handler it \
                         gives the pending value, and the service hears nothing of it after the \
                         handler returns"
                    ),
                )
                .help(format!(
                    "read a query in a binding: bind `{global}.{}(…)` to a property and read the \
                         property in the handler",
                    query.name
                ));
            }
        }
    }
}
