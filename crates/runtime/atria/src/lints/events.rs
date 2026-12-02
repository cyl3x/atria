//! The events rules.

use std::iter::once;

use super::view::{Config, Declared};
use super::{Group, Rule, Sink};
use crate::services::nearest;

pub(crate) const EVENT_UNKNOWN: Rule = Rule {
    name: "event-unknown",
    group: Group::Events,
    summary: "A callback is spelled almost like an event of a global but is none of its events, so no service calls it.",
    software_renderer: false,
    run: event_unknown,
};

fn event_unknown(config: &Config<'_>, out: &mut Sink<'_>) {
    events(config, out, false);
}

pub(crate) const EVENT_SIGNATURE: Rule = Rule {
    name: "event-signature",
    group: Group::Events,
    summary: "An event is declared with other argument types than the service passes.",
    software_renderer: false,
    run: event_signature,
};

fn event_signature(config: &Config<'_>, out: &mut Sink<'_>) {
    events(config, out, true);
}

/// An event of a global: its callback and the arguments as `name: type`.
struct Event {
    callback: String,
    arguments: Vec<String>,
}

/// A callback a window declares that is spelled almost like an event of a global (`<global>-…`,
/// the prefix of its events) but is none of them, or is one of them with other arguments: no
/// service calls it, and `atria msg call` doesn't reach the events either. One walk serves both
/// rules, each reporting its own: `signature` selects the one with other arguments.
fn events(config: &Config<'_>, out: &mut Sink<'_>, signature: bool) {
    let events: Vec<Event> = config
        .globals
        .iter()
        .flat_map(|global| &global.events)
        .map(|event| Event {
            callback: event.callback.clone(),
            arguments: event
                .arguments
                .iter()
                .map(|argument| format!("{}: {}", argument.name, argument.slint_type))
                .collect(),
        })
        .collect();
    let prefixes: Vec<(String, &'static str)> = config
        .globals
        .iter()
        .filter(|global| !global.events.is_empty())
        .map(|global| (global.event_prefix(), global.name))
        .collect();
    for window in &config.windows {
        let Some(root) = config
            .component(window.component)
            .map(|component| component.root)
        else {
            continue;
        };
        let components = once(config.component(window.component))
            .flatten()
            .chain(config.bases(root))
            .filter(|component| !component.library);
        for component in components {
            for declared in &component.callbacks {
                let Some((prefix, global)) = prefixes
                    .iter()
                    .find(|(prefix, _)| declared.name.starts_with(prefix.as_str()))
                else {
                    continue;
                };
                event_callback(out, signature, declared, (prefix, global), &events);
            }
        }
    }
}

/// The finding for the callback `declared`, named with `prefix`, the prefix of `global`'s
/// events: none when it is one of `events` and takes its arguments.
fn event_callback(
    out: &mut Sink<'_>,
    signature: bool,
    declared: &Declared,
    (prefix, global): (&str, &str),
    events: &[Event],
) {
    let name = &declared.name;
    if let Some(event) = events.iter().find(|event| &event.callback == name) {
        let types: Vec<&str> = event
            .arguments
            .iter()
            .filter_map(|argument| argument.split_once(": ").map(|(_, ty)| ty))
            .collect();
        if signature && declared.args != types {
            out.warning(
                declared.at,
                format!(
                    "`{name}` is an event of `{global}`, but takes ({}) where the event passes \
                     ({}): the event isn't delivered to it",
                    declared.args.join(", "),
                    types.join(", ")
                ),
                format!(
                    "declare it as `callback {name}({});`",
                    event.arguments.join(", ")
                ),
            );
        }
        return;
    }
    if signature {
        return;
    }
    let known: Vec<&str> = events
        .iter()
        .filter(|event| event.callback.starts_with(prefix))
        .map(|event| event.callback.as_str())
        .collect();
    // a name that only starts like the global's is the config's own
    let Some(nearest) = nearest(name, &known) else {
        return;
    };
    out.warning(
        declared.at,
        format!(
            "`{name}` is spelled like an event of `{global}` but is none of its events, so no \
             service calls it"
        ),
        format!(
            "did you mean `{nearest}`? A callback of the config's own needs a name further \
             from the events of `{global}`"
        ),
    );
}
