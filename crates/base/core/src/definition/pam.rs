//! [`PamNotice`], which the library declares once for every service that relays PAM.

use std::borrow::Cow;

use super::{Declarations, Shape, Value};

/// The library file that declares `PamNotice`.
const LIBRARY_FILE: &str = "pam.slint";

/// Something a PAM module said that needs no answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PamNotice {
    /// Whether it reports a problem rather than what to do next.
    pub error: bool,
    /// The message, as the module worded it.
    pub text: String,
}

impl Shape for PamNotice {
    const IS_STRUCT: bool = true;

    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("PamNotice")
    }

    /// The library declares it: the generated file imports it.
    fn declare(declarations: &mut Declarations) {
        declarations.import("PamNotice", LIBRARY_FILE);
    }

    fn to_value(&self) -> Value {
        Value::Struct(vec![
            (Cow::Borrowed("error"), Value::Bool(self.error)),
            (Cow::Borrowed("text"), Value::String(self.text.clone())),
        ])
    }

    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            error: value.field("error")?.as_bool()?,
            text: value.field("text")?.as_str()?.to_owned(),
        })
    }

    fn slint_field(field: &str) -> Option<&'static str> {
        match field {
            "error" => Some("error"),
            "text" => Some("text"),
            _ => None,
        }
    }
}
