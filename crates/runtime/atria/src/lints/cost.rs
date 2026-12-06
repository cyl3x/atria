//! The cost rules.

use std::collections::BTreeSet;
use std::time::Duration;

use atria_core::definition::{PropertyId, RateAskDef};

use super::view::{At, Base, CodeKind, Config, Literal, Repeat, Showing, TimerKind, Use, UseKind};
use super::{Group, Renderers, Rule, Sink};

pub(crate) const TIMER_WHILE_HIDDEN: Rule = Rule {
    name: "timer-while-hidden",
    group: Group::Cost,
    summary: "A `Timer` or an endless animation keeps running while its window is hidden.",
    renderers: Renderers::Both,
    run: timer_while_hidden,
};

/// A timer or an endless animation that keeps running while the window is hidden.
fn timer_while_hidden(config: &Config<'_>, out: &mut Sink<'_>) {
    for window in config
        .windows
        .iter()
        .filter(|window| window.showing == Showing::Hides)
    {
        let name = config.window_name(window);
        for reached in window.reached.iter().filter(|reached| !reached.conditional) {
            let Some(component) = config.component(reached.component) else {
                continue;
            };
            for index in component.elements.clone() {
                let Some(element) = config.element(index) else {
                    continue;
                };
                // an `if` decides whether the element exists; a `for` doesn't count
                if config
                    .ancestors(index)
                    .any(|each| matches!(each.repeat, Some(Repeat::If)))
                {
                    continue;
                }
                if let Some(timer) = &element.timer
                    && timer.always
                    && !timer.stops_itself
                {
                    out.warning(
                        element.at,
                        format!("a `Timer` runs while window `{name}` is hidden"),
                    )
                    .label(element.at, "wakes the shell each interval")
                    .help("bind `running` to `Surface.shown`");
                }
                for animate in element.animations.iter().filter(|animate| animate.endless) {
                    out.warning(
                        animate.at,
                        format!("an endless animation runs while window `{name}` is hidden"),
                    )
                    .label(animate.at, "keeps the shell drawing")
                    .help(
                        "bind `iteration-count` to `Surface.visible ? -1 : 1`, or start it \
                         from `Surface.visible`",
                    );
                }
            }
        }
    }
}

pub(crate) const TIMER_RESTARTED_WHILE_STOPPED: Rule = Rule {
    name: "timer-restarted-while-stopped",
    group: Group::Cost,
    summary: "`restart()` on a timer that nothing starts does nothing.",
    renderers: Renderers::Both,
    run: timer_restarted_while_stopped,
};

/// `restart()` on a timer that nothing starts: Slint's `restart` does nothing on a timer that
/// isn't running, so one that begins stopped and is never started stays stopped.
fn timer_restarted_while_stopped(config: &Config<'_>, out: &mut Sink<'_>) {
    #[derive(Default)]
    struct Calls {
        restarts: Vec<Option<At>>,
        starts: bool,
        stops: bool,
    }
    let mut calls: Vec<Calls> = config.timers.iter().map(|_| Calls::default()).collect();
    for element in &config.elements {
        for code in &element.codes {
            for call in &code.timers {
                let Some(timer) = calls.get_mut(call.timer) else {
                    continue;
                };
                match call.kind {
                    TimerKind::Start => timer.starts = true,
                    TimerKind::Stop => timer.stops = true,
                    TimerKind::Restart => timer.restarts.push(call.at),
                }
            }
        }
    }
    for (timer, calls) in config.timers.iter().zip(calls) {
        let stopped = timer.written.unwrap_or(!timer.two_way && calls.stops);
        if calls.starts || !stopped {
            continue;
        }
        for at in calls.restarts {
            out.warning(at, "`restart()` is called on a timer that nothing starts")
                .note("`restart()` does nothing on a timer that isn't running")
                .help("call `start()` when the timer isn't running");
        }
    }
}

pub(crate) const SIZE_ANIMATED: Rule = Rule {
    name: "size-animated",
    group: Group::Cost,
    summary: "`width` or `height` of an element in a layout is animated, directly or through a property it follows, so the layout runs again every frame.",
    renderers: Renderers::Both,
    run: size_animated,
};

/// `animate width` and `animate height` run the layout every frame, of an element in a layout or
/// one that holds a layout; a plain rectangle outside any layout has none to run. So does a
/// `width` or `height` bound to a property of its own `animate` (one hop). The finding sits at the
/// `animate` statement, where the author made the choice and an allow comment goes.
fn size_animated(config: &Config<'_>, out: &mut Sink<'_>) {
    for component in &config.components {
        for index in component.elements.clone() {
            let Some(element) = config.element(index) else {
                continue;
            };
            if !config.reaches_layout(index) {
                continue;
            }
            let sizes = (element.animations.iter())
                .filter(|animate| matches!(animate.property.as_str(), "width" | "height"));
            for animate in sizes {
                out.warning(
                    animate.statement.or(animate.at),
                    format!(
                        "animating `{}` runs the layout again every frame",
                        animate.property
                    ),
                )
                .help("animate `x`, `y`, `opacity` or a scale instead")
                .declared(component.declaration);
            }
            for size in ["width", "height"] {
                let Some(binding) = element.binding(size) else {
                    continue;
                };
                for read in &binding.refs {
                    let animated = (config.element(read.element).into_iter())
                        .flat_map(|target| &target.animations)
                        .filter(|animate| animate.own && animate.property == read.name);
                    for animate in animated {
                        out.warning(
                            animate.statement.or(animate.at),
                            format!(
                                "animating `{}` runs the layout again every frame",
                                animate.property
                            ),
                        )
                        .help("animate `x`, `y`, `opacity` or a scale instead")
                        .label(binding.at, format!("`{size}` follows it"))
                        .declared(component.declaration);
                    }
                }
            }
        }
    }
}

pub(crate) const FOR_LONG: Rule = Rule {
    name: "for-long",
    group: Group::Cost,
    summary: "A plain `for` builds a row for every entry of a list that can grow long, outside a `ListView`.",
    renderers: Renderers::Both,
    run: for_long,
};

/// A `for` over a list that can grow long, outside a `ListView`.
fn for_long(config: &Config<'_>, out: &mut Sink<'_>) {
    for element in config
        .elements
        .iter()
        .filter(|element| matches!(element.repeat, Some(Repeat::For)))
    {
        let Some(model) = element.model().filter(|model| model.bound.is_none()) else {
            continue;
        };
        let filtered = model.uses.iter().any(|used| {
            used.global == "Lists"
                && (used.name.starts_with("filter-") || used.name.starts_with("sort-"))
        });
        for used in &model.uses {
            let long = config.global(&used.global).is_some_and(|definition| {
                definition
                    .properties
                    .iter()
                    .any(|property| property.long && property.name == used.name)
            });
            if long {
                let message = if filtered {
                    format!(
                        "`for` builds a row for each entry of `{}.{}` that `Lists` keeps",
                        used.global, used.name
                    )
                } else {
                    format!(
                        "`for` builds a row for every entry of `{}.{}`, shown or not",
                        used.global, used.name
                    )
                };
                out.warning(element.at, message)
                    .help("show it in a `ListView`, which builds only the visible rows");
            }
        }
    }
}

pub(crate) const MEASURE_WHILE_HIDDEN: Rule = Rule {
    name: "measure-while-hidden",
    group: Group::Cost,
    summary: "An invisible element kept only to measure it holds its parent at least as large as itself.",
    renderers: Renderers::Both,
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
                "an invisible element holds its parent at least as large as itself",
            )
            .help("give it `x: 0;` if it only measures, or delete it");
        }
    }
}

pub(crate) const RATE_OVERRIDDEN: Rule = Rule {
    name: "rate-overridden",
    group: Group::Cost,
    summary: "A rate ask `<property>-every(interval)` has no effect: another read of the property in its window asks a shorter interval.",
    renderers: Renderers::Both,
    run: rate_overridden,
};

/// A rate ask, `<property>-every(interval)`, that another read of the property in the same
/// window asks a shorter interval of, in its scope or one around it: the window follows the
/// shortest interval asked, so the ask changes nothing.
fn rate_overridden(config: &Config<'_>, out: &mut Sink<'_>) {
    for window in &config.windows {
        let mut walk = RateWalk {
            config,
            scopes: vec![0],
            reads: Vec::new(),
        };
        walk.element(window.root, 0);
        let RateWalk { scopes, reads, .. } = walk;
        let encloses = |outer: usize, inner: usize| {
            let mut scope = inner;
            loop {
                if scope == outer {
                    return true;
                }
                match scopes.get(scope) {
                    Some(&parent) if parent != scope => scope = parent,
                    _ => return false,
                }
            }
        };
        for ask in reads.iter().filter(|read| read.ask) {
            let shorter = reads
                .iter()
                .filter(|read| {
                    read.global == ask.global
                        && read.property == ask.property
                        && read.interval < ask.interval
                        && encloses(read.scope, ask.scope)
                })
                .min_by_key(|read| read.interval);
            let Some(shorter) = shorter else {
                continue;
            };
            out.warning(ask.at, format!("`{}` has no effect", ask.name))
                .label(
                    shorter.at,
                    format!("asks every {}", compact(shorter.interval, " ")),
                )
                .note("a window follows a property at the shortest interval it asks")
                .help(
                    "ask the same interval everywhere, or move the faster read under the `if` that \
                     needs it",
                );
        }
    }
}

/// A read of a rate-driven property: bare, which asks the property's default interval, or a
/// `-every` ask.
struct RateRead<'a> {
    global: &'a str,
    property: PropertyId,
    /// `System.memory` for a bare read, `System.memory-every(3s)` for an ask.
    name: String,
    ask: bool,
    interval: Duration,
    scope: usize,
    at: Option<At>,
}

/// The reads of rate-driven properties in a window, with the `if` or `for` each is in: `scopes`
/// holds each scope's parent, the window being scope 0.
struct RateWalk<'c, 'd> {
    config: &'c Config<'d>,
    scopes: Vec<usize>,
    reads: Vec<RateRead<'d>>,
}

impl RateWalk<'_, '_> {
    /// `element` and what it holds, and the components it is of, in `scope`.
    fn element(&mut self, index: usize, scope: usize) {
        let Some(element) = self.config.element(index) else {
            return;
        };
        let mut inner = scope;
        if element.repeat.is_some() {
            inner = self.scopes.len();
            self.scopes.push(scope);
            if let Some(model) = element.model() {
                for used in &model.uses {
                    self.read(used, scope, model.at);
                }
            }
        }
        for code in element.dependencies() {
            for used in &code.uses {
                self.read(used, inner, code.at);
            }
        }
        for &child in &element.children {
            self.element(child, inner);
        }
        if let Base::Component(base) = element.base
            && let Some(base) = self.config.component(base)
        {
            self.element(base.root(), inner);
        }
    }

    fn read(&mut self, used: &Use, scope: usize, at: Option<At>) {
        let Some((global, id)) = self.config.read_of(used) else {
            return;
        };
        let name = used.name.as_str();
        // a `has-…` beside an ask asks nothing of its own
        let presence = global
            .properties
            .iter()
            .enumerate()
            .any(|(index, property)| {
                property.name == name
                    && property
                        .read
                        .is_some_and(|read| read.property.index != index)
            });
        if presence {
            return;
        }
        let ask = global.rates.iter().any(|ask| ask.name == name);
        let interval = if ask {
            if used.kind == UseKind::Read {
                return;
            }
            let Some(interval) = used
                .args
                .first()
                .and_then(|arg| arg.literal.as_ref())
                .and_then(Literal::duration)
            else {
                return;
            };
            if interval.is_zero() {
                return;
            }
            interval.max(RateAskDef::FLOOR)
        } else {
            let Some(rate) = global.rates.iter().find(|rate| rate.property == id) else {
                return;
            };
            rate.default
        };
        let label = if ask {
            format!("{}.{name}({})", global.name, compact(interval, ""))
        } else {
            format!("{}.{name}", global.name)
        };
        self.reads.push(RateRead {
            global: global.name,
            property: id,
            name: label,
            ask,
            interval,
            scope,
            at,
        });
    }
}

/// `3s` or `500ms` as a config writes it, `3 s` or `500 ms` with a `gap`.
fn compact(interval: Duration, gap: &str) -> String {
    if interval.subsec_millis() == 0 {
        format!("{}{gap}s", interval.as_secs())
    } else {
        format!("{}{gap}ms", interval.as_millis())
    }
}

/// Why `--renderer gpu` makes the check skip the rules that name it.
const SOFTWARE_RENDERER: &str = "the check assumes the software renderer, the default; `--renderer gpu` or `ATRIA_RENDERER=gpu` skips this lint";

pub(crate) const TRANSFORM_NOT_DRAWN: Rule = Rule {
    name: "transform-not-drawn",
    group: Group::Cost,
    summary: "`transform-rotation` or `transform-scale` is bound, and the software renderer, the default, does not draw it.",
    renderers: Renderers::Software,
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
                format!("`{}` is not drawn by the software renderer", binding.name),
            )
            .label(binding.at, "draws untransformed")
            .note(SOFTWARE_RENDERER)
            .help(
                "animate the size, the position or the opacity instead, or draw the shape with a \
                 `Path`",
            );
        }
    }
}

pub(crate) const BACKDROP_BLUR_NOT_DRAWN: Rule = Rule {
    name: "backdrop-blur-not-drawn",
    group: Group::Cost,
    summary: "`backdrop-blur` is bound, and the software renderer, the default, does not draw it.",
    renderers: Renderers::Software,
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
                "`backdrop-blur` is not drawn by the software renderer",
            )
            .label(binding.at, "draws without the blur")
            .note(SOFTWARE_RENDERER)
            .note("the GPU renderer blurs only what the same window drew under it")
            .help("draw a translucent `background` without the blur");
        }
    }
}

pub(crate) const CALL_PER_FRAME: Rule = Rule {
    name: "call-per-frame",
    group: Group::Cost,
    summary: "A binding that reads `animation-tick()` calls a `pure function` with arguments that don't change, which runs on every frame for nothing.",
    renderers: Renderers::Both,
    run: call_per_frame,
};

/// A call of a pure function of the config, none of whose arguments depends on the tick, in a
/// binding that runs on every frame.
fn call_per_frame(config: &Config<'_>, out: &mut Sink<'_>) {
    for (index, element) in config.elements.iter().enumerate() {
        let per_frame = (element.codes.iter())
            .filter(|code| code.kind == CodeKind::Binding && config.is_ticking(index, &code.name));
        for call in per_frame.flat_map(|code| &code.calls) {
            let varies = call.ticks
                || (call.callee.iter().chain(&call.reads))
                    .any(|read| config.is_ticking(read.element, &read.name));
            if call.pure && !varies {
                out.warning(
                    call.at,
                    format!(
                        "`{}(…)` runs every frame with arguments that don't change",
                        call.name
                    ),
                )
                .help("move it into a property of its own, which runs once");
            }
        }
    }
}

pub(crate) const TEXT_TRANSFORM_UNCACHED: Rule = Rule {
    name: "text-transform-uncached",
    group: Group::Cost,
    summary: "A `Text` under an animated `transform-rotation` or `transform-scale` is drawn again on every frame, as no `cache-rendering-hint: true` layer holds it.",
    renderers: Renderers::Gpu,
    run: text_transform_uncached,
};

/// An element whose `transform-rotation` or `transform-scale` is animated, with where.
#[derive(Clone)]
struct Turn {
    element: usize,
    property: &'static str,
    at: Option<At>,
}

/// A `Text` below an animated transform and below no `cache-rendering-hint: true` layer that is
/// inside it: a layer above the turning element is drawn again with it. The finding sits at the
/// `animate` or the binding, where the author decides.
struct TurnWalk<'c, 'd, 's, 'o> {
    config: &'c Config<'d>,
    out: &'o mut Sink<'s>,
    reported: BTreeSet<(usize, &'static str)>,
}

impl TurnWalk<'_, '_, '_, '_> {
    fn element(&mut self, index: usize, mut turns: Vec<Turn>) {
        let config = self.config;
        let cached = (config.chain(index))
            .find_map(|each| config.element(each)?.binding("cache-rendering-hint"))
            .is_some_and(|binding| matches!(binding.literal, Some(Literal::Bool(true))));
        if cached {
            turns.clear();
        } else {
            turns.extend(self.turning(index));
        }
        let text = config.chain(index).any(|each| {
            matches!(
                config.element(each).map(|element| &element.base),
                Some(Base::Builtin(name)) if name == "Text"
            )
        });
        if text {
            let at = config.element(index).and_then(|element| element.at);
            for turn in &turns {
                if self.reported.insert((turn.element, turn.property)) {
                    let kind = turn.property.trim_start_matches("transform-");
                    self.out
                        .warning(
                            turn.at,
                            format!("this text is drawn again on every frame of its {kind}"),
                        )
                        .label(at, "drawn again")
                        .help(
                            "set `cache-rendering-hint: true` on it or on the element that turns, \
                             and compare its edges",
                        );
                }
            }
        }
        let children: Vec<usize> = config
            .chain(index)
            .filter_map(|each| config.element(each))
            .flat_map(|each| each.children.clone())
            .collect();
        for child in children {
            self.element(child, turns.clone());
        }
    }

    /// The transforms of `index` that are animated: by an `animate`, or by a binding that runs on
    /// every frame; the first of the element and the components it inherits.
    fn turning(&self, index: usize) -> Vec<Turn> {
        let config = self.config;
        let mut turns = Vec::new();
        for property in ["transform-rotation", "transform-scale"] {
            let found = config.chain(index).find_map(|each| {
                let element = config.element(each)?;
                if let Some(animate) = element
                    .animations
                    .iter()
                    .find(|animate| animate.own && animate.property == property)
                {
                    return Some(animate.statement.or(animate.at));
                }
                let binding = element.binding(property)?;
                config.is_ticking(each, property).then_some(binding.at)
            });
            if let Some(at) = found {
                turns.push(Turn {
                    element: index,
                    property,
                    at,
                });
            }
        }
        turns
    }
}

/// `Text` that turns or scales without a layer to hold it.
fn text_transform_uncached(config: &Config<'_>, out: &mut Sink<'_>) {
    let mut walk = TurnWalk {
        config,
        out,
        reported: BTreeSet::new(),
    };
    for window in &config.windows {
        walk.element(window.root, Vec::new());
    }
}
