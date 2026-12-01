//! The headless session: a private sway, Hyprland or niri with its own session and system buses,
//! PipeWire, runtime directory and virtual input, invisible to the live desktop. Both the
//! `headless` command and the end-to-end kit and runner use it (docs/testing.md, "Headless
//! session"; decision 0035).
//!
//! The library is synchronous. A session is a directory, `<root>/<name>`, and its processes, which
//! carry `ATRIA_TEST_HEADLESS=<directory>` in their environment:
//!
//! - they are found by that marker and by nothing else, and stopped by PID: SIGTERM, 5 s, SIGKILL,
//!   with the marker read again before the SIGKILL;
//! - a directory is removed only once no process carries its marker;
//! - a [`Session::start`] that fails or is cancelled stops what it had started.
//!
//! # Hyprland
//!
//! Hyprland always tries aquamarine's DRM backend, and libseat's builtin backend then opens a seat
//! with no daemon and every `/dev/input/event*` and `/dev/dri/card*` the user may open: outside a
//! sandbox it reaches the live desktop's GPU and input. So Hyprland, and the labwc it nests in (the
//! wlroots headless backend gives aquamarine's Wayland backend the allocator that sway's parent
//! lacks), only ever run in user, mount and PID namespaces, with a `/dev` of null, zero, full,
//! random, urandom, a new shm and devpts and the render node (no tty, input or card), an empty
//! `/run/udev` and `/run/dbus`, `LIBSEAT_BACKEND=none` and a private HOME. The sandbox script
//! exits before it execs anything when one of its checks fails; the `mount` and `unshare` happen
//! inside the namespaces, which is why the sandbox and the stack are scripts (`files/`) the session
//! writes. Hyprland's socket paths add 90 bytes to its runtime directory and a socket path is at
//! most 107, so its runtime directory is a short `/tmp/ahy.XXXXXX` that `runtime` links to, removed
//! by `stop`.
//!
//! niri runs in the same sandbox and stack (`files/niri-stack.sh`): with `WAYLAND_DISPLAY` set it
//! uses its winit backend, never the TTY backend, and the stack never passes `--session`.
//!
//! [`measure()`] and [`bench()`] are the numbers of docs/performance.md read from a shell in a
//! session: the idle window, memory, threads and latencies, and the gates of
//! `tests/bench/budgets.json`.
//!
//! [`Session::command`] is a command that runs inside a started session; convert it with
//! `tokio::process::Command::from` for an async caller.

#![allow(
    missing_docs,
    reason = "a test kit for this repository's tests, not a published interface"
)]
#![expect(
    clippy::missing_errors_doc,
    reason = "every error is a variant of `Error`, whose messages say what failed"
)]

mod bench;
mod compositor;
mod env;
mod error;
mod latency;
mod lifecycle;
mod measure;
mod procs;
mod report;
mod session;
mod sessions;
mod tools;

pub use bench::{BenchOptions, DEFAULT_ROUNDS, bench};
pub use compositor::Compositor;
pub use env::Environment;
pub use error::Error;
pub use lifecycle::{Gpu, StartOptions, is_short_runtime, short_runtime_fits};
pub use measure::measure;
pub use session::{Session, valid_name};
pub use sessions::{
    Entry, GRACE, KEEP_MB, MIN_FREE_KB, State, Stopped, keep_kb, prune_plan, pruned_note,
};
pub use tools::{Background, Held, Walk};
