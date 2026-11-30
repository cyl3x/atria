//! The `Greetd` global of the `@atria` library: logging in through greetd, the login manager,
//! for a greeter config.
//!
//! The [`Greetd`] service publishes one [`GreetdState`] snapshot. It speaks greetd's IPC protocol
//! on the socket greetd names in `$GREETD_SOCK`, on the services runtime, and drives the PAM
//! conversation from the actions of the global: begin a login, answer a question, start a
//! session, cancel. Around it, each read when a run starts: the users to choose from
//! (`/etc/passwd` in a uid range), the Wayland sessions (`wayland-sessions` desktop files in the
//! XDG data directories), and the user and session chosen last (a file the greeter user writes).
//! Its backends and files are given in its [`GreetdConfig`]. The state is plain data; a
//! [`Secret`](atria_core::Secret) never enters it or a log.
//!
//! # Notes
//!
//! - **Users and sessions are read from the system,** not given to the config: every
//!   distribution keeps these files where display managers read them, and a list from Nix would
//!   need a format of its own. `Backends` names every path, so a NixOS module points
//!   `XDG_DATA_DIRS` at the session files it builds, and tests at fixtures. Both are read when a
//!   run starts, on the blocking pool; a user or session added while the greeter shows appears
//!   after its restart.
//!   - **Users:** `/etc/passwd` entries with a uid from 1000 to 60000 (`login.defs`' defaults)
//!     and a shell other than `nologin` or `false` (an empty one is `/bin/sh`), which leaves out
//!     Nix's build users. The label is the GECOS field's first part, else the login name; the
//!     avatar a file named like the user in AccountsService's icons directory. By uid. `login`
//!     takes any name, so hidden accounts log in too.
//!   - **Sessions:** `wayland-sessions/*.desktop` in each directory of `$XDG_DATA_DIRS`
//!     (`/usr/local/share:/usr/share` when unset), then `/usr/share` if it isn't among them. The
//!     first file of an id wins, a `Hidden` one included; `Hidden`, `NoDisplay`, and files without
//!     `Name` or `Exec` are left out. `Name` (not
//!     localized), `Exec` without field codes (`%U`, `%f`, …), `DesktopNames`. By name. `TryExec`
//!     isn't checked; X11 sessions aren't offered, since greetd starts no X server.
//! - **Remembered choice:** the file `Backends::memory` names (`atria/greetd.json` in
//!   `$XDG_STATE_HOME`, else in `$HOME/.local/state`) holds the last user and the last session of
//!   each user (the 16 most recent) whose login started a session; a `start` with `remember` false
//!   leaves it alone. It's read when a run starts, published only for the users and sessions
//!   still listed, and written once greetd accepted the session: atomically, synced, before
//!   `started` is published, since the greeter exits right after. The greeter user has no home, so
//!   its wrapper sets `XDG_STATE_HOME` to a directory it may write.
//! - **The way out:** once greetd accepted a session, the service asks the runtime to quit, as
//!   `atria msg quit` does, and the compositor's last command ends the compositor when the
//!   runtime exits, so greetd starts the session at once.
//! - **Recovery:** no `$GREETD_SOCK`, or a socket that doesn't exist, is `Unavailable` for good
//!   (`wait_for_backend` never resolves): greetd creates its socket before it starts the greeter.
//!   Everything else is `Retry`; a login under way is lost, as greetd cancels it when the
//!   connection closes, and the next run starts `idle`. While the service is unavailable the
//!   global shows nothing, the users and sessions included.
//! - **Secrets:** a `Secret`'s `Debug` is redacted, so actions and requests can be logged whole;
//!   secrets never enter the state. The service's own copies, the `Secret` and the encoded
//!   request, are wiped when dropped; copies in a text input, the kernel's socket buffers and
//!   greetd are out of its reach.

mod conversation;
mod error;
mod files;
mod ipc;
mod service;
mod sessions;
mod state;
mod users;
mod view;

pub use error::Error;
pub use service::{Backends, Greetd, GreetdConfig};
pub use state::{
    Failure, FailureKind, GreetdState, LastSession, Notice, NoticeKind, Prompt, PromptKind,
    Remembered, Session, SessionId, Stage, User, UserName,
};
pub use view::{
    Answer, Cancel, GreetdFailureReason, GreetdNotice, GreetdPhase, GreetdSession, GreetdUser,
    GreetdView, Login, Start,
};
