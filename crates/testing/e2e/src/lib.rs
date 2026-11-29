//! The end-to-end test kit: a test starts a shell in the headless session, finds elements over IPC
//! and acts through the session's virtual keyboard and pointer (docs/testing.md).
//!
//! ```ignore
//! let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
//! let calculator = shell.window("atria-calculator");
//! shell.call("calculator", &[]);
//! shell.keyboard().type_text("6 * 7");
//! expect(calculator.id("answer")).to_have_text("= 42");
//! ```
//!
//! Every wait polls and fails with what was expected and what was last seen; the kit itself has no
//! fixed sleeps (a test's own are listed in docs/testing.md). A failed test keeps its artefacts
//! (screenshot, stats, elements, the kit's action log, the shell's log) in the shell's directory,
//! which is printed. A shell that ends before the test does, other than through [`Shell::kill`],
//! [`Shell::terminate`], [`Shell::quit`] or [`Shell::wait_for_exit`], fails the test, and a query
//! to a shell that does not answer fails it too: a crash never reads as an element that is gone.
//! A test fails by panicking, which is what this crate is for, so it allows `panic` and printing
//! to stderr.

#![allow(
    missing_docs,
    reason = "a test kit for this repository's tests, not a published interface"
)]
#![expect(
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::missing_panics_doc,
    reason = "a test kit fails a test by panicking, which every doc here says once, and reports on stderr"
)]

mod client;
mod dnd;
mod events;
mod expect;
mod fakes;
mod overlay;
mod pipewire;
mod place;
mod selection;
mod session;
mod shell;
mod target;
mod watch;
mod window;

use std::env;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use atria_ipc::{Request, Response, Stats};

pub use atria_headless_input::Button;
pub use client::{Client, InputMethodHolder, TextField};
pub use dnd::{Actions, DragSource};
pub use events::{Event, Events, Fields, Mark};
pub use expect::{Expect, expect};
pub use fakes::{
    Access, Backlight, BatteryState, Bluetooth, Call, Called, Faked, Fakes, Greetd, Handle, Logind,
    Media, Network, Pad, PadButton, PadKind, Pending, Polkit, PolkitRequest, PowerProfiles, Rfkill,
    Times, Tray, Upower, fakes, try_fakes,
};
pub use overlay::Overlay;
pub use pipewire::{Direction, Stream, Streams};
pub use place::{Bounds, Placed, SwayWindow};
pub use selection::{SelectionOwner, Serves};
pub use session::{Binding, Compositor, CompositorFrozen, OutputsKept, Session, WithoutFakes};
pub use shell::{Footprint, Keyboard, Pointer, Shell, ShellBuilder, SpareKeyboard};
pub use target::{DropMode, DropTarget};
pub use window::{Locator, Window};

const POLL: Duration = Duration::from_millis(20);

/// A path inside the repository, for the configs a test starts.
pub fn repo(path: impl AsRef<Path>) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join(path)
}

/// Polls `check` until it is true, failing the test after the timeout (5 s;
/// `ATRIA_TEST_TIMEOUT_MS` overrides).
pub fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let timeout = timeout();
    let held = retry(timeout, || check().ok_or_else(String::new));
    assert!(held.is_ok(), "expected {what}, not within {timeout:?}");
}

/// Polls `check` until it is true, failing the test after `within`, for what takes longer than an
/// expectation waits.
pub fn eventually_within(within: Duration, what: &str, mut check: impl FnMut() -> bool) {
    let held = retry(within, || check().ok_or_else(String::new));
    assert!(held.is_ok(), "expected {what}, not within {within:?}");
}

/// How long an expectation or a locator waits.
pub(crate) fn timeout() -> Duration {
    env::var("ATRIA_TEST_TIMEOUT_MS")
        .ok()
        .and_then(|text| text.parse().ok())
        .map_or(Duration::from_secs(5), Duration::from_millis)
}

/// Runs `probe` every 20 ms until it succeeds, or returns the last failure after `timeout`.
pub(crate) fn retry<T>(
    timeout: Duration,
    mut probe: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match probe() {
            Ok(value) => return Ok(value),
            Err(seen) if Instant::now() >= deadline => return Err(seen),
            Err(_) => pause(POLL),
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "the one place the kit waits between two looks"
)]
pub(crate) fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

/// `CLOCK_MONOTONIC` in nanoseconds, the clock the shell's frame stamps use.
pub(crate) fn monotonic_ns() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(now.tv_nsec).unwrap_or(0))
}

/// One request to the shell of this session.
pub(crate) fn request(request: &Request) -> Result<Response, String> {
    match atria_ipc::send(request).map_err(|error| error.to_string())? {
        Response::Error { message, hints, .. } => Err(format!("{message} {}", hints.join(" "))),
        response => Ok(response),
    }
}

pub(crate) fn stats() -> Result<Stats, String> {
    match request(&Request::Stats)? {
        Response::Ok {
            stats: Some(stats), ..
        } => Ok(*stats),
        other => Err(format!("unexpected answer to stats: {other:?}")),
    }
}
