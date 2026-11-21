//! The published state: who keeps the session from idling. Its view is the `IdleInhibitors` global,
//! and `ui/idleinhibitors.slint` is generated from these types.

use atria_core::definition::{Project, Shape, View};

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

/// The inhibitors, as the service publishes them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InhibitState {
    /// Whether the service owns `org.freedesktop.ScreenSaver`: false while another program does.
    pub serving: bool,
    /// The `ScreenSaver` inhibitors newest first, then logind's.
    pub inhibitors: Vec<Inhibitor>,
}

/// The programs that keep the session from going idle, and whether the shell serves
/// `org.freedesktop.ScreenSaver` for them.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(
    global = "IdleInhibitors",
    availability,
    available_doc = "Whether the service runs: it does while another program owns `org.freedesktop.ScreenSaver` (`serving` is false then), and logind's locks still show. `inhibitors` is empty while it doesn't."
)]
pub struct InhibitView {
    /// Whether the shell serves `org.freedesktop.ScreenSaver`: false while another program owns
    /// the name, which then gets the programs' requests; the shell serves it when that program
    /// leaves.
    pub serving: bool,
    /// Whether anything keeps the session from idling: `inhibitors` isn't empty. A config holds its
    /// idle actions (`Idle.idle-for` turning true) while this is true.
    #[view(watched)]
    pub inhibited: bool,
    /// Every inhibitor: the programs that called `org.freedesktop.ScreenSaver.Inhibit`, newest
    /// first, then logind's locks that block `idle` and belong to this user's account, to root or
    /// to a system service; another account's lock keeps nothing from idling. A program that
    /// leaves the bus or calls `UnInhibit` leaves the list.
    #[view(by_position, watched)]
    pub inhibitors: Vec<Inhibitor>,
}

impl Project<InhibitState> for InhibitView {
    fn project(state: &InhibitState, (): &()) -> Self {
        Self {
            serving: state.serving,
            inhibited: !state.inhibitors.is_empty(),
            inhibitors: state.inhibitors.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibited_while_any_inhibitor_is_listed() {
        let none = InhibitState::default();
        assert!(!InhibitView::project(&none, &()).inhibited);

        let one = InhibitState {
            serving: true,
            inhibitors: vec![Inhibitor {
                application: "mpv".into(),
                reason: "playing".into(),
                source: InhibitorSource::ScreenSaver,
            }],
        };
        let view = InhibitView::project(&one, &());
        assert!(view.inhibited && view.serving);
        assert_eq!(view.inhibitors, one.inhibitors);
    }
}
