//! The helper process: numbat behind a line protocol on stdin and stdout, run as the hidden
//! `atria calculate`. It owns the evaluation and nothing else: no tokio, no threads, no
//! network. [`calculate`] is the whole of the subcommand.

use std::io::{self, BufRead, Write};
use std::panic::{self, AssertUnwindSafe};

use numbat::markup::plain_text_format;
use numbat::module_importer::BuiltinModuleImporter;
use numbat::resolver::CodeSource;
use numbat::{Context, FormatOptions, InterpreterSettings};
use rustix::process::{Resource, Rlimit, setrlimit};
use serde::{Deserialize, Serialize};

use crate::view::CalculatorFailureReason;

/// The longest expression the helper evaluates, in characters; a longer one is refused. numbat's
/// parser and type checker recurse over nested expressions, and this keeps the stack they need
/// below the main thread's.
pub(crate) const MAX_EXPRESSION: usize = 1000;

/// The helper's address space, in bytes: past it an allocation fails and the helper ends, which
/// the service sees as a crash.
pub(crate) const MEMORY_LIMIT: u64 = 512 * 1024 * 1024;

/// The longest value or error, in characters: the supervisor's line limit is 64 KiB, and a longer
/// line would be cut.
const MAX_ANSWER: usize = 10_000;

/// Why an evaluation has no value, as the helper prints it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Refusal {
    pub(crate) reason: CalculatorFailureReason,
    pub(crate) detail: String,
}

impl Refusal {
    pub(crate) fn new(reason: CalculatorFailureReason, detail: &str) -> Self {
        Self {
            reason,
            detail: detail.to_owned(),
        }
    }
}

/// What the service sends: one per line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Request {
    pub(crate) id: u64,
    pub(crate) expression: String,
}

/// What the helper prints: `ready` once, when the prelude is loaded (with a `failure` when it
/// didn't load), then one answer per request. An answer with neither `value` nor `failure` is a
/// statement that has no value, such as a definition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Reply {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ready: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) failure: Option<Refusal>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde calls skip_serializing_if with a reference"
)]
fn is_zero(id: &u64) -> bool {
    *id == 0
}

/// numbat with its prelude loaded, which evaluates each expression in a copy of it: a `let` or an
/// `fn` the user typed doesn't outlive its expression, so one launcher session's definitions never
/// reach the next.
pub(crate) struct Evaluator {
    prelude: Context,
    format: FormatOptions,
    /// Why the prelude didn't load (a system without a time zone database is one cause): the
    /// context then lacks the units and most functions.
    unloaded: Option<String>,
}

impl std::fmt::Debug for Evaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Evaluator").finish_non_exhaustive()
    }
}

impl Evaluator {
    /// Loads numbat's prelude from the modules built into the binary, which takes a moment.
    #[must_use]
    pub(crate) fn new() -> Self {
        let mut prelude = Context::new(BuiltinModuleImporter::default());
        // a prelude that fails to load leaves a context without units; every expression then
        // answers with an error of its own, and the ready line says why
        let unloaded = prelude
            .interpret("use prelude", CodeSource::Internal)
            .err()
            .map(|error| short(&error.to_string()));
        Self {
            prelude,
            unloaded,
            format: FormatOptions {
                // the value is copied into other programs
                digit_separator: String::new(),
                ..FormatOptions::default()
            },
        }
    }

    /// The value of `expression` with its unit as plain text, `Ok(None)` for a statement without
    /// one, or how it failed, with numbat's message on one line.
    ///
    /// # Errors
    ///
    /// The expression is longer than [`MAX_EXPRESSION`], doesn't parse or type check, or fails
    /// while running.
    pub(crate) fn evaluate(&self, expression: &str) -> Result<Option<String>, Refusal> {
        if expression.chars().count() > MAX_EXPRESSION {
            return Err(Refusal::new(
                CalculatorFailureReason::TooLong,
                &format!("the expression is longer than {MAX_EXPRESSION} characters"),
            ));
        }
        let mut context = self.prelude.clone();
        // numbat's `print` writes to stdout, which carries the protocol
        let mut settings = InterpreterSettings {
            print_fn: Box::new(|_| {}),
        };
        let (statements, result) = context
            .interpret_with_settings(&mut settings, expression, CodeSource::Text)
            .map_err(|error| {
                Refusal::new(CalculatorFailureReason::Invalid, &short(&error.to_string()))
            })?;
        let markup = result.to_markup(
            statements.last(),
            context.dimension_registry(),
            false,
            false,
            &self.format,
        );
        let text = plain_text_format(&markup, false);
        let text = text.trim();
        Ok((!text.is_empty()).then(|| cut(text)))
    }
}

impl Default for Evaluator {
    fn default() -> Self {
        Self::new()
    }
}

/// An error message on one line: its lines joined, cut short.
fn short(message: &str) -> String {
    let lines: Vec<&str> = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return "the expression failed".to_owned();
    }
    cut(&lines.join("; "))
}

fn cut(text: &str) -> String {
    if text.chars().count() <= MAX_ANSWER {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(MAX_ANSWER).collect();
    cut.push('…');
    cut
}

/// Evaluates the requests on `input` one at a time and writes each answer to `output`, after a
/// `ready` line once `evaluator` is loaded. Ends when `input` does. A line that isn't a request
/// is skipped.
///
/// # Errors
///
/// Reading `input` or writing `output` failed.
pub(crate) fn serve(
    evaluator: &Evaluator,
    input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    write_line(
        &mut output,
        &Reply {
            ready: true,
            failure: evaluator
                .unloaded
                .as_deref()
                .map(|detail| Refusal::new(CalculatorFailureReason::Unavailable, detail)),
            ..Reply::default()
        },
    )?;
    for line in input.lines() {
        let Ok(request) = serde_json::from_str::<Request>(&line?) else {
            continue;
        };
        // numbat panics on some input (an exponent that overflows): that is an answer, and the
        // prelude is intact since each expression ran in a copy
        let answer =
            panic::catch_unwind(AssertUnwindSafe(|| evaluator.evaluate(&request.expression)))
                .unwrap_or_else(|_| {
                    Err(Refusal::new(
                        CalculatorFailureReason::Unavailable,
                        "the evaluation failed",
                    ))
                });
        let reply = match answer {
            Ok(value) => Reply {
                id: request.id,
                value,
                ..Reply::default()
            },
            Err(failure) => Reply {
                id: request.id,
                failure: Some(failure),
                ..Reply::default()
            },
        };
        write_line(&mut output, &reply)?;
    }
    Ok(())
}

fn write_line(output: &mut impl Write, reply: &Reply) -> io::Result<()> {
    let mut line = serde_json::to_string(reply).map_err(io::Error::other)?;
    line.push('\n');
    output.write_all(line.as_bytes())?;
    output.flush()
}

/// Limits the process's address space to [`MEMORY_LIMIT`], for good: the limit can't be raised
/// again. It also turns off core dumps, since a helper that hits the limit aborts and its dump
/// would be as large as the limit.
fn limit_resources() -> io::Result<()> {
    let both = |bytes| Rlimit {
        current: Some(bytes),
        maximum: Some(bytes),
    };
    setrlimit(Resource::Core, both(0)).map_err(io::Error::from)?;
    setrlimit(Resource::As, both(MEMORY_LIMIT)).map_err(io::Error::from)
}

/// `atria calculate`: limits the process's memory, loads numbat, and serves the requests on
/// standard input until it closes.
///
/// # Errors
///
/// The limit couldn't be set (the helper then evaluates nothing), or standard input or output
/// failed.
pub fn calculate() -> io::Result<()> {
    limit_resources()?;
    let evaluator = Evaluator::new();
    serve(&evaluator, io::stdin().lock(), io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::io::Cursor;

    use super::*;

    fn value(expression: &str) -> String {
        match Evaluator::new().evaluate(expression) {
            Ok(Some(value)) => value,
            other => panic!("{expression}: {other:?}"),
        }
    }

    #[test]
    fn a_unit_converts() {
        assert_eq!(value("3 ft to cm"), "91.44 cm");
    }

    #[test]
    fn arithmetic_gives_the_number_without_grouping() {
        assert_eq!(value("1234567 * 100"), "123456700");
        assert_eq!(value("2 + 3 * 4"), "14");
        assert_eq!(value("5 km / 20 min -> km/h"), "15.0 km/h");
    }

    #[test]
    fn an_error_is_one_line_of_words() {
        let evaluator = Evaluator::new();
        assert_eq!(
            evaluator.evaluate("1 / 0"),
            Err(Refusal::new(
                CalculatorFailureReason::Invalid,
                "Division by zero"
            ))
        );
        assert_eq!(
            evaluator.evaluate("1 m + 1 s"),
            Err(Refusal::new(
                CalculatorFailureReason::Invalid,
                "left hand side: Length; right hand side: Time"
            ))
        );
        let Err(failure) = evaluator.evaluate("foo(") else {
            panic!("parsed");
        };
        assert!(!failure.detail.contains('\n'), "{failure:?}");
    }

    #[test]
    fn an_expression_over_the_cap_is_refused_without_evaluating() {
        let evaluator = Evaluator::new();
        let longest = "1".repeat(MAX_EXPRESSION);
        assert!(evaluator.evaluate(&longest).is_ok());
        let Err(failure) = evaluator.evaluate(&format!("{longest}1")) else {
            panic!("evaluated");
        };
        assert_eq!(failure.reason, CalculatorFailureReason::TooLong);
        assert!(failure.detail.contains("1000 characters"), "{failure:?}");
    }

    #[test]
    fn a_definition_has_no_value_and_ends_with_its_expression() {
        let evaluator = Evaluator::new();
        assert_eq!(evaluator.evaluate("let x = 5"), Ok(None));
        assert_eq!(evaluator.evaluate("fn f(x) = x + 1"), Ok(None));
        assert!(evaluator.evaluate("x").is_err(), "a let leaked");
        assert!(evaluator.evaluate("f(1)").is_err(), "a fn leaked");
        assert_eq!(
            evaluator.evaluate("let y = 2; y * 3"),
            Ok(Some("6".to_owned()))
        );
        assert_eq!(evaluator.evaluate(""), Ok(None));
    }

    #[test]
    fn the_ready_line_says_why_the_prelude_did_not_load() {
        let ready = |evaluator: &Evaluator| {
            let mut output = Vec::new();
            serve(evaluator, Cursor::new(""), &mut output).expect("serves");
            let first = output
                .split(|&byte| byte == b'\n')
                .next()
                .unwrap_or_default();
            serde_json::from_slice::<Reply>(first).expect("a reply")
        };
        let mut evaluator = Evaluator::new();
        assert_eq!(ready(&evaluator).failure, None, "the built-in modules load");
        evaluator.unloaded = Some("Unknown time zone 'UTC'".to_owned());
        let line = ready(&evaluator);
        assert!(line.ready);
        assert_eq!(
            line.failure.map(|failure| failure.detail).as_deref(),
            Some("Unknown time zone 'UTC'")
        );
    }

    #[test]
    fn print_writes_nothing_to_the_protocol() {
        assert_eq!(Evaluator::new().evaluate("print(\"hi\")"), Ok(None));
    }

    #[test]
    fn deeply_nested_parentheses_within_the_cap_are_answered() {
        // on a thread with the stack of the helper's main thread: a test thread has a quarter
        let depth = MAX_EXPRESSION / 2 - 1;
        let expression = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
        let answered = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || Evaluator::new().evaluate(&expression))
            .map(std::thread::JoinHandle::join);
        assert_matches!(answered, Ok(Ok(Ok(Some(_)))));
    }

    #[test]
    fn a_panic_in_numbat_is_an_answer() {
        // the exponent of the dimension overflows in a debug build, and wraps in a release one
        let expression = format!("{}1{}", "sqrt(".repeat(150), ")".repeat(150));
        let mut output = Vec::new();
        let request = format!("{{\"id\":1,\"expression\":\"{expression}\"}}\n");
        assert!(serve(&Evaluator::new(), Cursor::new(request), &mut output).is_ok());
        assert_eq!(String::from_utf8_lossy(&output).lines().count(), 2);
    }

    #[test]
    fn the_server_says_ready_and_answers_a_line_per_request() {
        let input = Cursor::new(
            "{\"id\":1,\"expression\":\"1 + 1\"}\nnot json\n{\"id\":2,\"expression\":\"1 / 0\"}\n{\"id\":3,\"expression\":\"let a = 1\"}\n",
        );
        let mut output = Vec::new();
        assert!(serve(&Evaluator::new(), input, &mut output).is_ok());
        assert_eq!(
            String::from_utf8_lossy(&output),
            "{\"ready\":true}\n{\"id\":1,\"value\":\"2\"}\n{\"id\":2,\"failure\":{\"reason\":\"invalid\",\"detail\":\"Division by zero\"}}\n{\"id\":3}\n"
        );
    }
}
