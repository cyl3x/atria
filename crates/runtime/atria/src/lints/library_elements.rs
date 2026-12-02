//! The library elements rules.

use super::{Group, Rule, pending};

pub(crate) const SECRET_FIELD_HANDLER_REPLACED: Rule = Rule {
    name: "secret-field-handler-replaced",
    group: Group::LibraryElements,
    summary: "An `accepted` or `edited` handler on a `SecretField` replaces its clearing, and the secret stays in the field.",
    software_renderer: false,
    run: pending,
};

pub(crate) const CLICK_AREA_HANDLER_REPLACED: Rule = Rule {
    name: "click-area-handler-replaced",
    group: Group::LibraryElements,
    summary: "A `pointer-event` or `scroll-event` handler on a `ClickArea` replaces what makes its callbacks work.",
    software_renderer: false,
    run: pending,
};
