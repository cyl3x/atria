//! Scientific calculation with units by [numbat](https://numbat.dev), for launchers.
//!
//! [`Calculator`] answers the expressions the bindings of counting windows ask about, and
//! [`CalculatorView`] is what the `Calculator` global shows. [`calculate`] is the helper process the
//! service drives.
//!
//! # Notes
//!
//! - **A helper process evaluates.** numbat has recursive functions and lists, and its parser is
//!   private, so a definition can't be refused before it runs: `fn f(x) = f(x)` or
//!   `sum(range(1, 1e9))` would hang or exhaust memory, and in the shell that is the desktop gone.
//!   The helper is the hidden subcommand `atria calculate` (the running binary, from
//!   `std::env::current_exe`), which limits its own address space to 512 MiB (`RLIMIT_AS`) before it
//!   loads anything: an allocation past it fails and the helper ends. The service kills the helper
//!   when an evaluation outlasts [`Backends::time_limit`], 500 ms by default.
//! - **Line protocol,** JSON objects one per line. The service sends `{"id": 7, "expression":
//!   "3 ft to cm"}`; the helper prints `{"ready": true}` once numbat's prelude is loaded, then per
//!   request `{"id": 7, "value": "91.44 cm"}`, `{"id": 7, "failure": {"reason": "invalid",
//!   "detail": "…"}}`, or just the `id` for a statement without a value (a definition). A value is
//!   numbat's own plain text with no colours and no digit grouping, since it is copied into other
//!   programs; a value or error over 10 000 characters is cut.
//! - **A crash** (the memory limit, a panic in numbat, a stack overflow) fails the expression
//!   `unavailable`; a new helper starts at once while expressions are live. The log names the
//!   global and how the helper ended, never an expression, and not the helper's stderr, which may
//!   quote it.
//! - **No network.** numbat is built without its exchange-rate fetching and its plotting, so the
//!   currency units have no rates and no code in the process reaches a socket.
//! - **Recovery:** a program that isn't there or can't be executed ([`Error::Start`]) is
//!   `Unavailable` with the reason `not running`; other failures to start it are `Retry`.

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
