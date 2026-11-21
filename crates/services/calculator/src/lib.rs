//! The calculator service: scientific calculation with units by [numbat](https://numbat.dev), for
//! launchers. [`Calculator`] is an actor on atria-core's runtime that answers the expressions
//! the windows' bindings ask about; the crate also owns the `Calculator` global of the `@atria`
//! library: [`CalculatorView`] is what it shows, and `ui/calculator.slint` is generated from it.
//! [`calculate`] is the helper the service drives.
//!
//! # Notes
//!
//! - **A helper process evaluates.** numbat has recursive functions and lists, and its parser is
//!   private, so a definition can't be refused before it runs: `fn f(x) = f(x)` or
//!   `sum(range(1, 1e9))` would hang or exhaust memory, and in the shell that is the desktop
//!   gone. The helper is the hidden subcommand `atria calculate` (the running binary, from
//!   `std::env::current_exe`, so the pages are shared with the shell's own), which limits its own
//!   address space to 512 MiB (`RLIMIT_AS`) before it loads anything: an allocation past it
//!   fails and the helper ends. The service kills its process group when an evaluation takes
//!   longer than 500 ms.
//! - **Line protocol,** JSON objects one per line. The service sends `{"id": 7, "expression":
//!   "3 ft to cm"}`; the helper prints `{"ready": true}` once numbat's prelude is loaded, then
//!   `{"id": 7, "value": "91.44 cm"}` or `{"id": 7, "failure": {"reason": "invalid", "detail":
//!   "…"}}` per request, or just the `id` for a statement without a value (a definition). A value
//!   is numbat's own plain text with no colours and no digit grouping, since it is copied into
//!   other programs; a value or error over 10 000 characters is cut. An expression over 1000
//!   characters is refused unevaluated: that bounds the recursion of numbat's parser and type
//!   checker.
//! - **A copy of the prelude per expression.** `Context` is `Clone`, and each expression runs
//!   in a copy, so a `let` or `fn` of one launcher session never reaches the next, and an
//!   expression that fails half way leaves nothing behind. The copy costs milliseconds.
//! - **Time limit.** The deadline starts when the helper has loaded the prelude and has the
//!   expression, so the helper's start isn't charged to the first expression. Past it the
//!   service kills the helper, answers `took too long`, and starts a new one at once while the
//!   calculator is wanted, so it is loaded for the next expression.
//! - **Live expressions.** A binding that calls `Calculator.result(expression)` is the request:
//!   the expressions that counting windows' bindings call it with are the service's asks. It
//!   evaluates each that has no answer, in the order asked, and answers the live expressions
//!   only. One expression is evaluated at a time; one that leaves the live set before its turn is
//!   never evaluated, and an answer to one that left meanwhile is dropped, so typing keeps one
//!   answer. The request goes to the helper from the actor, one line at a time: a line is far
//!   below the pipe's buffer, so the write never waits for a helper that is busy.
//! - **Only while asked.** The helper runs while any expression is live (an empty field counts,
//!   so numbat is loaded when the first key comes); with none it is killed and the answers are
//!   forgotten. At rest nothing runs.
//! - **A crash** (the memory limit, a panic in numbat, a stack overflow) is failed `unavailable`; a
//!   new helper starts at once while expressions are live. The log names the global and how the
//!   helper ended, never an expression, and not the helper's stderr, which may quote it.
//! - **No network.** numbat is built without its exchange-rate fetching and its plotting, so the
//!   currency units have no rates and no code in the process reaches a socket.
//! - **Recovery:** a program that isn't there or can't be executed is `Unavailable` with the
//!   reason `not running`, logged at `warn`, and the global has no `available`; other failures to start
//!   it are `Retry`.

mod backends;
mod error;
mod helper;
mod service;
mod view;

pub use backends::Backends;
pub use error::Error;
pub use helper::calculate;
pub use service::Calculator;
pub use view::{
    CalculatorFailureReason, CalculatorResult, CalculatorState, CalculatorView, Result,
};
