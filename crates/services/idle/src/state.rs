//! The published state: what keeps the session from idling, and the idle timeouts. Its view is the
//! `Idle` global, and `ui/idle.slint` is generated from these types.

use atria_core::UnavailableReason;
use atria_core::definition::{Activity, Project, Query, Shape, View};
use std::time::Duration;

/// How many characters of an inhibitor's `application` and `reason` are kept.
pub(crate) const MAX_TEXT: usize = 200;

/// Where an inhibitor comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "IdleInhibitorSource")]
pub enum InhibitorSource {
    /// A program called `org.freedesktop.ScreenSaver.Inhibit`, which browsers and players do while
    /// a video plays.
    ScreenSaver,
    /// logind holds an inhibitor lock for `idle` for this user's account, root or a system
    /// service. Another account's lock isn't listed.
    Logind,
}

/// Something that keeps the session from idling.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
#[shape(name = "IdleInhibitor")]
pub struct Inhibitor {
    /// Who asked: the `application` of `Inhibit`, or the `who` of the logind lock. Cut to 200
    /// characters.
    pub application: String,
    /// Why: the `reason` of `Inhibit`, or the `why` of the logind lock. Cut to 200 characters.
    pub reason: String,
    /// Which interface it came through.
    pub source: InhibitorSource,
}

/// The service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdleState {
    /// Whether the compositor has `ext-idle-notify-v1` and a seat to watch.
    pub idle_supported: bool,
    /// Whether the inhibitors can be listed: the service serves or follows
    /// `org.freedesktop.ScreenSaver`, or follows logind.
    pub inhibitors_available: bool,
    /// Whether the service owns `org.freedesktop.ScreenSaver`: false while another program does,
    /// and while no `IdleInhibitorServer` is placed.
    pub serving: bool,
    /// The `ScreenSaver` inhibitors newest first, then logind's.
    pub inhibitors: Vec<Inhibitor>,
}

/// Whether the user has been idle, and what keeps the session from going idle: the compositor's
/// idle notifications and the programs that inhibit through `org.freedesktop.ScreenSaver` or a
/// logind lock.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(
    global = "Idle",
    availability,
    available_doc = "Whether the service reaches the compositor and the compositor has `ext-idle-notify-v1` and a seat to watch; `availability` is `not-supported` when it hasn't. `idle-for` is false while it isn't. The inhibitors have their own `inhibitors-available`."
)]
pub struct IdleView {
    /// Whether the inhibitors can be listed: an `IdleInhibitorServer` is placed, or logind is
    /// followed, which it is while a window reads `inhibited` or `inhibitors` or asks `idle-for`.
    /// `inhibited` and `inhibitors` are empty while it isn't, and `idle-for` then follows the
    /// compositor alone.
    pub inhibitors_available: bool,
    /// Whether the shell serves `org.freedesktop.ScreenSaver`: only while an `IdleInhibitorServer`
    /// is placed, and false while another program owns the name, which then gets the programs'
    /// requests; the shell serves it when that program leaves.
    pub serving: bool,
    /// Whether anything keeps the session from idling: `inhibitors` isn't empty. `idle-for` is
    /// false while this is true.
    ///
    /// Kept current only while a counting window reads it.
    #[view(watched)]
    pub inhibited: bool,
    /// Every inhibitor: the programs that called `org.freedesktop.ScreenSaver.Inhibit`, newest
    /// first, then logind's locks that block `idle` and belong to this user's account, to root or
    /// to a system service; another account's lock keeps nothing from idling. When logind blocks
    /// `idle` without naming a holder, one row stands for it, named `logind`. A program that
    /// leaves the bus or calls `UnInhibit` leaves the list.
    #[view(by_position, watched)]
    pub inhibitors: Vec<Inhibitor>,
}

impl Project<IdleState> for IdleView {
    fn project(state: &IdleState, (): &()) -> Self {
        Self {
            inhibitors_available: state.inhibitors_available,
            serving: state.serving,
            inhibited: !state.inhibitors.is_empty(),
            inhibitors: state.inhibitors.clone(),
        }
    }

    fn unavailable(state: &IdleState) -> Option<UnavailableReason> {
        (!state.idle_supported).then_some(UnavailableReason::NotSupported)
    }
}

/// Whether the user has had no keyboard or pointer input for `timeout`, and nothing inhibits idle.
///
/// True from `timeout` after the last input until the next input. False before the compositor
/// reports it, while the compositor lacks the protocol, while `inhibited`, and for a timeout of 0.
/// A window's `inhibit-idle` keeps the compositor from reporting.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = bool)]
pub struct IdleFor {
    /// How long without input; 0 is never idle.
    pub timeout: Duration,
}

/// Serves `org.freedesktop.ScreenSaver` while it exists, so that browsers and players that call
/// `Inhibit` keep the session from idling. Without it no program can inhibit through the shell,
/// and `serving` is false.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct IdleInhibitorServer;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibited_while_any_inhibitor_is_listed() {
        let none = IdleState::default();
        assert!(!IdleView::project(&none, &()).inhibited);

        let one = IdleState {
            serving: true,
            inhibitors: vec![Inhibitor {
                application: "mpv".into(),
                reason: "playing".into(),
                source: InhibitorSource::ScreenSaver,
            }],
            ..IdleState::default()
        };
        let view = IdleView::project(&one, &());
        assert!(view.inhibited && view.serving);
        assert_eq!(view.inhibitors, one.inhibitors);
    }

    #[test]
    fn the_protocol_decides_the_availability() {
        let mut state = IdleState::default();
        assert_eq!(
            IdleView::unavailable(&state),
            Some(UnavailableReason::NotSupported)
        );
        state.idle_supported = true;
        assert_eq!(IdleView::unavailable(&state), None);
    }
}
