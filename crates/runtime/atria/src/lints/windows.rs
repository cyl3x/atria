//! The windows rules.

use super::{Group, Rule};

pub(crate) const SHOWN_WHILE_STARTS_SHOWN: Rule = Rule {
    name: "shown-while-starts-shown",
    group: Group::Windows,
    summary: "`shown-while` on a window that starts shown does nothing.",
    software_renderer: false,
};

pub(crate) const SHOWN_WHILE_READS_WATCHED: Rule = Rule {
    name: "shown-while-reads-watched",
    group: Group::Windows,
    summary: "`shown-while` built on a watched or rate-driven property cannot change while the window is hidden.",
    software_renderer: false,
};

pub(crate) const REVEAL_EDGE_WITHOUT_EDGE: Rule = Rule {
    name: "reveal-edge-without-edge",
    group: Group::Windows,
    summary: "`reveal-edge` on a window anchored to no single edge does nothing.",
    software_renderer: false,
};

pub(crate) const LOCK_TRANSPARENT: Rule = Rule {
    name: "lock-transparent",
    group: Group::Windows,
    summary: "A lock window's `background` is not opaque, so the lock shows no desktop.",
    software_renderer: false,
};
