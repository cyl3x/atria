//! The `Sources`, `Exec` and `User` globals of the `@atria` library: values read from shell
//! commands and files on the services runtime while a counting window asks for them, commands run
//! in the background, and who runs the shell. [`Sources`] reads one source for every distinct `Sources.output` call that a
//! counting window's binding makes, and answers it with its value, and its attempt says whether it
//! runs; [`Exec`] starts programs; [`User`] is the account and its folders.
//!
//! # Notes
//!
//! - **Intervals** are timers at the multiples of the interval on the wall clock, so sources and
//!   other services wake together.
//! - **Files** are watched through the file's directory, filtered by name, so a rename over the
//!   file and a file that isn't there yet both work; a file under a directory that isn't there
//!   yet is followed from the nearest directory that is. Only regular files are read: a named
//!   pipe, a device and a directory are `not supported`, since reading one can wait for ever.
//!   Files in `/proc` and `/sys` announce nothing and keep their interval.
//! - **`User.dirs`** is read from `user-dirs.dirs` while a counting window reads it, with a watch
//!   on the file's directory that exists only as long; `$HOME` is the only variable expanded, and
//!   `$HOME` alone counts as not set. The rest of [`User`] is read once, when the service starts.
//! - **`Exec.spawn`** starts `argv[0]` with the rest (no shell, a process group of its own) and
//!   asks the user manager over zbus (`StartTransientUnit`,
//!   `app-atria-<program>-<pid>.scope`) to move it into a scope (all of it is
//!   `atria_dbus::Launcher`), so a restart of the shell's unit doesn't kill it. With no manager
//!   (the headless session) or a refusal it logs at `debug` and runs on in the shell's cgroup. The
//!   bus connection is made by the first spawn. The window that called asks the compositor for an
//!   xdg-activation token first, which the program finds in `XDG_ACTIVATION_TOKEN` and
//!   `DESKTOP_STARTUP_ID`. Only ignored tests reach the scope (`cargo test -p atria-dbus --
//!   --ignored`, which needs the desktop's manager).
//! - **Stopping** the service leaves `Exec.shell` commands running until the shell's unit ends,
//!   and `Exec.spawn`ed programs outlive it in their scopes.

mod exec;
mod exec_result;
mod service;
mod source;
mod user;
mod user_dirs;
mod view;

pub use exec::{Exec, ExecConfig, ExecState};
pub use exec_result::{ExecFailureReason, ExecResult, Result as ExecResultAsk};
pub use service::{Error, Sources};
pub use source::{Input, Interval, Spec};
pub use user::{User, UserConfig, UserState};
pub use user_dirs::UserDirs;
pub use view::{Output, Refresh, SourceFailureReason, SourceOutput, SourcesState, SourcesView};
