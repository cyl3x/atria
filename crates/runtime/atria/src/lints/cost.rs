//! The cost rules.

use super::{Group, Rule, pending};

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
    run: pending,
};

pub(crate) const FOR_LONG: Rule = Rule {
    name: "for-long",
    group: Group::Cost,
    summary: "A plain `for` builds a row for every entry of a list that can grow long, outside a `ListView`.",
    software_renderer: false,
    run: pending,
};

pub(crate) const MEASURE_WHILE_HIDDEN: Rule = Rule {
    name: "measure-while-hidden",
    group: Group::Cost,
    summary: "An invisible element kept only to measure it holds its parent at least as large as itself.",
    software_renderer: false,
    run: pending,
};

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
    run: pending,
};

pub(crate) const BACKDROP_BLUR_NOT_DRAWN: Rule = Rule {
    name: "backdrop-blur-not-drawn",
    group: Group::Cost,
    summary: "`backdrop-blur` is bound, and the software renderer, the default, does not draw it.",
    software_renderer: true,
    run: pending,
};
