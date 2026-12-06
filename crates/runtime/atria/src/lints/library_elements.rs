//! The library elements rules.

use super::view::Config;
use super::{Group, Renderers, Rule, Sink};

pub(crate) const SECRET_FIELD_HANDLER_REPLACED: Rule = Rule {
    name: "secret-field-handler-replaced",
    group: Group::LibraryElements,
    summary: "An `accepted` or `edited` handler on a `SecretField` replaces its clearing, and the secret stays in the field.",
    renderers: Renderers::Both,
    run: secret_field_handler_replaced,
};

fn secret_field_handler_replaced(config: &Config<'_>, out: &mut Sink<'_>) {
    replaced_handlers(config, out, "SecretField");
}

pub(crate) const CLICK_AREA_HANDLER_REPLACED: Rule = Rule {
    name: "click-area-handler-replaced",
    group: Group::LibraryElements,
    summary: "A `pointer-event` or `scroll-event` handler on a `ClickArea` replaces what makes its callbacks work.",
    renderers: Renderers::Both,
    run: click_area_handler_replaced,
};

fn click_area_handler_replaced(config: &Config<'_>, out: &mut Sink<'_>) {
    replaced_handlers(config, out, "ClickArea");
}

/// A callback of a library element that the element sets itself.
struct Replaced {
    component: &'static str,
    handler: &'static str,
    /// What the component's own handler does, which a handler of the config takes away.
    note: &'static str,
    help: &'static str,
}

const REPLACED: &[Replaced] = &[
    Replaced {
        component: "SecretField",
        handler: "accepted",
        note: "the field's own handler calls `submitted` and clears the text: without it the secret stays in the field",
        help: "handle `submitted(secret)` for Return, and `field.clear()` after sending by a button",
    },
    Replaced {
        component: "SecretField",
        handler: "edited",
        note: "the field's own handler calls `typed` and restarts `clear-after`: without it the text is never cleared by time",
        help: "handle `typed()` for an edit",
    },
    Replaced {
        component: "ClickArea",
        handler: "pointer-event",
        note: "the area's own handler calls `clicked-with`, `pressed-with`, `released-with`, `held` and `clicked`",
        help: "use `clicked-with`, `pressed-with`, `released-with` and `held`, or a `TouchArea` to handle `pointer-event` yourself",
    },
    Replaced {
        component: "ClickArea",
        handler: "scroll-event",
        note: "the area's own handler calls `stepped`",
        help: "use `stepped(steps)`, or a `TouchArea` to handle `scroll-event` yourself",
    },
];

/// A handler written on an element of the library's `component` for a callback that the
/// component's own behaviour sets: it replaces that behaviour.
fn replaced_handlers(config: &Config<'_>, out: &mut Sink<'_>, component: &str) {
    for (index, element) in config.elements.iter().enumerate() {
        for replaced in REPLACED
            .iter()
            .filter(|replaced| replaced.component == component)
        {
            let Some(handler) = element.binding(replaced.handler) else {
                continue;
            };
            if config
                .bases(index)
                .any(|base| base.library && base.name == replaced.component)
            {
                out.warning(
                    handler.at,
                    format!(
                        "`{}` replaces `{}`'s own handler",
                        replaced.handler, replaced.component
                    ),
                )
                .note(replaced.note)
                .help(replaced.help);
            }
        }
    }
}
