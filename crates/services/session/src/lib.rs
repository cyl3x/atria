//! The machine's power actions, and whether logind allows each.
//!
//! [`Session`] publishes one [`SessionState`] and takes [`Perform`] from the `Session` global of the
//! `@atria` library; `ui/session.slint` is generated from the state. [`Backends`] gives the system
//! bus, and D-Bus types stay private.
//!
//! # Notes
//!
//! - **Actions:** power off, reboot, suspend, hibernate, log out, in that order. The service reads
//!   logind's `CanPowerOff`, `CanReboot`, `CanSuspend` and `CanHibernate` when it starts, and again
//!   while a counting window reads `actions`: when it starts to, and on logind's `SessionNew`,
//!   `SessionRemoved` and `PrepareForShutdown` signals and when its `BlockInhibited` changes, since
//!   a session that is still closing after a logout makes logind answer `challenge` and nothing
//!   signals its end. logind sends no signal when polkit's rules change. Without a reader no signal
//!   is followed. `Session.action(kind)` answers one action in the frame, from the same state.
//! - **Inhibitors:** each action lists the programs whose logind `block` lock covers it
//!   (`shutdown` covers power off and reboot, `sleep` suspend and hibernate); log out has none.
//!   `delay` locks (NetworkManager and UPower hold some for `sleep`) don't block and aren't listed.
//!   `ListInhibitors` is called only when `BlockInhibited` names `shutdown` or `sleep`.
//! - **Log out:** `Terminate` on the shell's own session, found as the lock service finds it
//!   (`GetSessionByPID`, else `GetSession("auto")`). It has no `Can…` call: its permission is `yes`
//!   when that session is found, which a shell with none to end (a bare test machine) lacks, and
//!   `no` without one.
//! - **Permission:** see [`SessionPermission`] for the mapping of logind's answers. `perform` calls
//!   `PowerOff`, `Reboot`, `Suspend`, `Hibernate` (and `Terminate` for log out) with `interactive`
//!   true, so an action logind would ask about asks polkit, which prompts through the session's
//!   agent (atria's `Polkit` global, where a config places one) and refuses at once when none is
//!   registered. While a block lock is held, a `perform` needs polkit's `-ignore-inhibit`
//!   authorization (`auth_admin_keep` by default), which the interactive call asks for.
//! - **Writes** go out on a task of their own and time out after 5 s, as the answers do; one
//!   logind refuses is logged and doesn't end the run. Calls for one action run in order, so a
//!   hung one holds up only the next one for the same action. `perform` isn't checked against the
//!   state, and is dropped while logind can't be asked, so a power-off never waits for logind to
//!   come back and then runs.
//! - **Recovery:** a logind that is not on the bus is `Unavailable`, and `wait_for_backend`
//!   resolves when its name appears; the list is empty meanwhile (the global's `available` is
//!   false). A bus that can't be reached, a call that fails otherwise, or a signal stream that
//!   ended with the connection is `Retry`. The streams outlive a logind restart: zbus follows its
//!   name to the new owner.

mod error;
mod logind;
mod service;
mod state;

pub use error::Error;
pub use service::{Backends, Session};
pub use state::{
    Action, Perform, SessionAction, SessionActionKind, SessionInhibitor, SessionPermission,
    SessionState,
};
