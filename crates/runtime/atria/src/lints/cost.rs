//! The cost rules.

use super::view::{Config, Literal, Repeat};
use super::{Group, Rule, Sink, pending};

pub(crate) const TIMER_WHILE_HIDDEN: Rule = Rule {
    name: "timer-while-hidden",
    group: Group::Cost,
    summary: "A `Timer` or an endless animation keeps running while its window is hidden.",
    software_renderer: false,
    run: pending,
};

pub(crate) const TIMER_RESTARTED_WHILE_STOPPED: Rule = Rule {
    name: "timer-restarted-while-stopped",
    group: Group::Cost,
    summary: "`restart()` on a timer that nothing starts does nothing.",
    software_renderer: false,
    run: pending,
};

pub(crate) const SIZE_ANIMATED: Rule = Rule {
    name: "size-animated",
    group: Group::Cost,
    summary: "`width` or `height` of an element in a layout is animated, so the layout runs again every frame.",
    software_renderer: false,
    run: size_animated,
};

/// `animate width` and `animate height` run the layout every frame, of an element in a layout or
/// one that holds a layout; a plain rectangle outside any layout has none to run. The finding
/// sits at the `animate` statement, where the author made the choice and an allow comment goes.
fn size_animated(config: &Config<'_>, out: &mut Sink<'_>) {
    for (index, element) in config.elements.iter().enumerate() {
        let sizes: Vec<_> = element
            .animations
            .iter()
            .filter(|animate| matches!(animate.property.as_str(), "width" | "height"))
            .collect();
        if sizes.is_empty() || !config.reaches_layout(index) {
            continue;
        }
        for animate in sizes {
            out.warning_declared(
                animate.statement.or(animate.at),
                element.declaration,
                format!(
                    "animating `{}` runs the layout again every frame",
                    animate.property
                ),
                "animate `x`, `y`, `opacity` or a scale instead".to_owned(),
            );
        }
    }
}

pub(crate) const FOR_LONG: Rule = Rule {
    name: "for-long",
    group: Group::Cost,
    summary: "A plain `for` builds a row for every entry of a list that can grow long, outside a `ListView`.",
    software_renderer: false,
    run: for_long,
};

/// A `for` over a list that can grow long, outside a `ListView`.
fn for_long(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in config
        .elements
        .iter()
        .filter(|element| matches!(element.repeat, Some(Repeat::For)))
    {
        let Some(model) = element.model() else {
            continue;
        };
        for used in &model.uses {
            let long = config.global(&used.global).is_some_and(|definition| {
                definition
                    .properties
                    .iter()
                    .any(|property| property.long && property.name == used.name)
            });
            if long {
                out.warning(
                    element.at,
                    format!(
                        "`for` builds a row for every entry of `{}.{}`, shown or not",
                        used.global, used.name
                    ),
                    "show it in a `ListView`, which builds only the visible rows".to_owned(),
                );
            }
        }
    }
}

pub(crate) const MEASURE_WHILE_HIDDEN: Rule = Rule {
    name: "measure-while-hidden",
    group: Group::Cost,
    summary: "An invisible element kept only to measure it holds its parent at least as large as itself.",
    software_renderer: false,
    run: measure_while_hidden,
};

/// An element that is invisible for good (`opacity: 0` or `visible: false`, constant) and has no
/// `x` or `y`, in a parent that is no layout: the compiler merges its layout info into the
/// parent's, so it holds the parent at least as large as itself.
fn measure_while_hidden(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        let Some(parent) = element.parent else {
            continue;
        };
        if config.is_layout(parent)
            || element.binding("x").is_some()
            || element.binding("y").is_some()
        {
            continue;
        }
        let constant = |name: &str, value: fn(&Literal) -> bool| {
            element.binding(name).is_some_and(|binding| {
                !binding.two_way && binding.literal.as_ref().is_some_and(value)
            })
        };
        if constant("opacity", Literal::is_zero) || constant("visible", Literal::is_false) {
            out.warning(
                element.at,
                "the element holds its parent at least as large as itself although it is invisible"
                    .to_owned(),
                "give it `x: 0;` if it only measures; delete it otherwise".to_owned(),
            );
        }
    }
}

pub(crate) const RATE_OVERRIDDEN: Rule = Rule {
    name: "rate-overridden",
    group: Group::Cost,
    summary: "A rate ask `<property>-every(interval)` has no effect: another read of the property in its window asks a shorter interval.",
    software_renderer: false,
    run: pending,
};

pub(crate) const TRANSFORM_NOT_DRAWN: Rule = Rule {
    name: "transform-not-drawn",
    group: Group::Cost,
    summary: "`transform-rotation` or `transform-scale` is bound, and the software renderer, the default, does not draw it.",
    software_renderer: true,
    run: transform_not_drawn,
};

/// A binding of `transform-rotation` or `transform-scale`, which the software renderer leaves
/// out.
fn transform_not_drawn(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for binding in element.bindings().filter(|binding| {
            matches!(
                binding.name.as_str(),
                "transform-rotation"
                    | "transform-scale"
                    | "transform-scale-x"
                    | "transform-scale-y"
            )
        }) {
            out.warning(
                binding.at,
                format!(
                    "`{}` is not drawn by the software renderer this check assumes (`--renderer` is not `gpu`): the element draws untransformed. With `--renderer gpu` (`ATRIA_RENDERER=gpu`) it draws, and the check skips this lint",
                    binding.name
                ),
                "animate the size, the position or the opacity instead, or draw the shape with a `Path`".to_owned(),
            );
        }
    }
}

pub(crate) const BACKDROP_BLUR_NOT_DRAWN: Rule = Rule {
    name: "backdrop-blur-not-drawn",
    group: Group::Cost,
    summary: "`backdrop-blur` is bound, and the software renderer, the default, does not draw it.",
    software_renderer: true,
    run: backdrop_blur_not_drawn,
};

/// A binding of `backdrop-blur`, which the software renderer leaves out.
fn backdrop_blur_not_drawn(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in &config.elements {
        for binding in element
            .bindings()
            .filter(|binding| binding.name == "backdrop-blur")
        {
            out.warning(
                binding.at,
                "`backdrop-blur` is not drawn by the software renderer this check assumes (`--renderer` is not `gpu`): the rectangle draws without the blur. With `--renderer gpu` (`ATRIA_RENDERER=gpu`) it blurs only what its own window drew under it, and the check skips this lint".to_owned(),
                "draw a translucent `background` without the blur, or check with `--renderer gpu` (`ATRIA_RENDERER=gpu`) and allow the lint where the blur is meant".to_owned(),
            );
        }
    }
}
