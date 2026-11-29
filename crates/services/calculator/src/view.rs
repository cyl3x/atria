//! What the `Calculator` global declares: the answer to an expression, and the ask that is the
//! request for it.

use std::fmt;

use atria_core::definition::{Project, Query, Shape, View, failure_reason};
use serde::{Deserialize, Serialize};

/// Why an expression has no value.
#[failure_reason(
    unavailable = "The helper that evaluates isn't running, ended, or couldn't evaluate it. The next expression starts a new one.",
    timed_out = "It took longer than half a second and was stopped.",
    invalid = "numbat refused it: it doesn't parse or type check, or it failed while running, such as a division by zero. `detail` is numbat's message."
)]
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalculatorFailureReason {
    /// It is longer than 1000 characters and wasn't evaluated.
    TooLong,
}

/// The answer to an expression.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct CalculatorResult {
    /// The value with its unit, such as `91.44 cm`; empty while `!has-value`.
    #[shape(
        has_doc = "Whether the expression has a value: not a failure, and not a definition or an empty expression."
    )]
    pub value: Option<String>,
}

/// What the service publishes: nothing. The answers go with the asks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CalculatorState;

/// Scientific calculation with units, by numbat (<https://numbat.dev>): `3 ft to cm`, `sin(30°)`,
/// `5 km / 20 min -> km/h`. No helper runs until a shown window's
/// binding calls `result`: the call is the request, and an expression nothing
/// depends on any more is forgotten.
///
/// The evaluation runs in a helper process with its own memory limit, one expression at a time:
/// the expressions that wait for it are the ones some shown window still asks about, and one that
/// takes longer than half a second fails with the reason `timed-out`. A definition (`let`,
/// `fn`) lives for its expression only. There are no currency exchange rates, since nothing in
/// the shell touches the network.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "Calculator")]
pub struct CalculatorView {}

impl Project<CalculatorState> for CalculatorView {
    fn project(_state: &CalculatorState, (): &()) -> Self {
        Self {}
    }
}

/// The answer to `expression`: its value, once the helper has evaluated it. Its attempt
/// (`result-attempt`) is `busy` until then, and `failed` when the expression has no value for a
/// reason: `invalid`, `too-long`, `timed-out`, or `unavailable` when the helper ended. The call is
/// the request: the helper starts while a shown window's binding depends on a call, evaluates each
/// expression asked about once, and the binding runs again when the answer arrives. An empty
/// expression is `done` at once with no value; one longer than 1000 characters fails with
/// `too-long`. A binding that calls it with the text of a field asks about each text it passes
/// through, and only the latest one is kept.
#[derive(Clone, PartialEq, Eq, Hash, Query)]
#[query(answer = CalculatorResult, attempt)]
pub struct Result {
    /// What the user typed.
    pub expression: String,
}

impl fmt::Debug for Result {
    /// The expression may be anything the user typed, so it never shows.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Result")
            .field("expression", &self.expression.chars().count())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_asked_expression_never_shows_in_the_debug_text() {
        let asked = Result {
            expression: "my secret sum".to_owned(),
        };
        assert_eq!(format!("{asked:?}"), "Result { expression: 13 }");
    }

    #[test]
    fn a_reason_crosses_the_helper_protocol_by_its_name() {
        let text = serde_json::to_string(&CalculatorFailureReason::TimedOut).unwrap_or_default();
        assert_eq!(text, r#""timed-out""#);
        assert_eq!(
            serde_json::from_str(&text).ok(),
            Some(CalculatorFailureReason::TimedOut)
        );
    }
}
