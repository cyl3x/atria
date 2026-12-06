//! The input rules.

use super::view::{Base, Config, Literal};
use super::{Group, Renderers, Rule, Sink};

pub(crate) const FOCUS_SCOPE_OVER_AREAS: Rule = Rule {
    name: "focus-scope-over-areas",
    group: Group::Input,
    summary: "A `FocusScope` that fills its parent lies over the areas before it and takes their first press.",
    renderers: Renderers::Both,
    run: focus_scope_over_areas,
};

/// Builtins that take the pointer.
const POINTER_TAKERS: &[&str] = &["TouchArea", "TextInput", "Flickable"];

fn focus_scope_over_areas(config: &Config<'_>, out: &mut Sink<'_>) {
    for (index, element) in config.elements.iter().enumerate() {
        if !matches!(&element.base, Base::Builtin(name) if name == "FocusScope") {
            continue;
        }
        let bound_false = |name: &str| {
            element
                .binding(name)
                .is_some_and(|code| code.literal.as_ref().is_some_and(Literal::is_false))
        };
        let placed = ["x", "y", "width", "height"]
            .iter()
            .any(|name| element.binding(name).is_some());
        if bound_false("focus-on-click")
            || placed
            || element
                .children
                .iter()
                .any(|&child| takes_pointer(config, child))
        {
            continue;
        }
        let Some(parent) = element.parent.and_then(|parent| config.element(parent)) else {
            continue;
        };
        let under = parent
            .children
            .iter()
            .take_while(|&&sibling| sibling != index)
            .any(|&sibling| takes_pointer(config, sibling));
        if under {
            out.warning(
                element.at,
                "this `FocusScope` takes the first press of the areas under it",
            )
            .note("it lies over the areas before it, and the press that gives it the focus is accepted there and never reaches them")
            .help("wrap the content in it, or set `focus-on-click: false`");
        }
    }
}

/// Whether `element` or something under it takes the pointer.
fn takes_pointer(config: &Config<'_>, element: usize) -> bool {
    is_pointer_taker(config, element)
        || config.element(element).is_some_and(|element| {
            element
                .children
                .iter()
                .any(|&child| takes_pointer(config, child))
        })
}

/// Whether `element` is one, or a component that holds one.
fn is_pointer_taker(config: &Config<'_>, element: usize) -> bool {
    match config.element(element).map(|element| &element.base) {
        Some(Base::Builtin(name)) => POINTER_TAKERS.contains(&name.as_str()),
        Some(Base::Component(component)) => config.component(*component).is_some_and(|component| {
            component
                .elements
                .clone()
                .any(|inner| inner != element && is_pointer_taker(config, inner))
        }),
        _ => false,
    }
}
