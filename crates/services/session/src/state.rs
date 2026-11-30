//! The published state: each power action and whether logind allows it. The state is also the
//! `Session` global's view.

use atria_core::definition::{FunctionOver, Project, PropertyId, Query, Shape, View};

/// A power action of the machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
pub enum SessionActionKind {
    /// Switches the computer off.
    #[default]
    PowerOff,
    /// Restarts the computer.
    Reboot,
    /// Suspends to memory.
    Suspend,
    /// Suspends to disk.
    Hibernate,
    /// Ends the shell's own login session, which closes every program in it.
    LogOut,
}

impl SessionActionKind {
    /// Every action, in the order the state lists them.
    pub const ALL: [Self; 5] = [
        Self::PowerOff,
        Self::Reboot,
        Self::Suspend,
        Self::Hibernate,
        Self::LogOut,
    ];

    /// logind's method taking the action.
    pub(crate) const fn method(self) -> &'static str {
        match self {
            Self::PowerOff => "PowerOff",
            Self::Reboot => "Reboot",
            Self::Suspend => "Suspend",
            Self::Hibernate => "Hibernate",
            Self::LogOut => "Terminate",
        }
    }

    /// logind's method answering whether the action is allowed; for log out, the lookup of the
    /// session to end.
    pub(crate) const fn can_method(self) -> &'static str {
        match self {
            Self::PowerOff => "CanPowerOff",
            Self::Reboot => "CanReboot",
            Self::Suspend => "CanSuspend",
            Self::Hibernate => "CanHibernate",
            Self::LogOut => "GetSessionByPID",
        }
    }
}

/// How many characters of an inhibitor's `application` and `reason` are kept.
pub(crate) const MAX_TEXT: usize = 200;

/// How many inhibitors one action lists: any local account may take a lock.
pub(crate) const MAX_INHIBITORS: usize = 64;

/// A program that holds a block lock on an action, as the confirm step of a power menu names it.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct SessionInhibitor {
    /// Who holds the lock: the `who` of the logind lock. Cut to 200 characters.
    pub application: String,
    /// Why: the `why` of the logind lock. Cut to 200 characters.
    pub reason: String,
}

impl SessionActionKind {
    /// The word of a lock's `what` that covers the action, `None` for the action no lock covers.
    pub(crate) const fn covered_by(self) -> Option<&'static str> {
        match self {
            Self::PowerOff | Self::Reboot => Some("shutdown"),
            Self::Suspend | Self::Hibernate => Some("sleep"),
            Self::LogOut => None,
        }
    }
}

/// Whether the machine lets the user take an action.
///
/// logind's `yes` is `yes`. Its `challenge` (polkit would ask) and the answers of an action a lock
/// blocks (`inhibitor-blocked`, `challenge-inhibitor-blocked`) are `authenticate`; `no`, `na` (the
/// hardware doesn't support it) and any other word are `no`. `log-out` has no such answer: it is
/// `yes` when logind knows the shell's session, and `no` otherwise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub enum SessionPermission {
    /// Not at all: logind said `no` or `na`, or says something this doesn't know.
    #[default]
    No,
    /// After polkit's authentication, which the session's agent asks for (a password): logind
    /// said `challenge`, or a block lock holds the action back.
    Authenticate,
    /// At once, without a password.
    Yes,
}

impl SessionPermission {
    /// The permission logind's answer to a `Can…` call gives.
    pub(crate) fn of_answer(answer: &str) -> Self {
        match answer {
            "yes" => Self::Yes,
            "challenge" => Self::Authenticate,
            answer if answer.contains("inhibit") => Self::Authenticate,
            _ => Self::No,
        }
    }
}

/// An action and whether the machine lets the user take it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct SessionAction {
    /// The action this row is for; each action has one row.
    pub id: SessionActionKind,
    /// Whether the user may take it, and whether after a password. A blocked action (see
    /// `inhibitors`) is `authenticate`: `Session.perform` takes it after polkit's authentication.
    pub permission: SessionPermission,
    /// The programs that block the action: logind's `block` locks (not `delay` ones, which only
    /// hold it up for a moment) whose `what` covers it, `shutdown` for power-off and reboot and
    /// `sleep` for suspend and hibernate, in the order logind lists them, at most 64. Log-out has
    /// none. While one is held logind doesn't answer `yes`, so `permission` is `authenticate`, and
    /// `Session.perform` asks polkit for its `-ignore-inhibit` action, which an ordinary user may
    /// take only after authenticating.
    pub inhibitors: Vec<SessionInhibitor>,
}

/// The machine's power actions.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(
    global = "Session",
    availability,
    available_doc = "Whether logind can be asked; `actions` is empty while it can't."
)]
pub struct SessionState {
    /// Every action, once, in the order power-off, reboot, suspend, hibernate, log-out; the
    /// actions stay put.
    #[view(key = id, watched)]
    pub actions: Vec<SessionAction>,
}

impl Project<SessionState> for SessionState {
    fn project(state: &SessionState, (): &()) -> Self {
        state.clone()
    }
}

/// The row of `Session.actions` for the action `kind`, answered in the frame from the state: a
/// button reads its own action without searching the list. Before logind has answered, and while
/// it can't be asked, the action is not permitted and has no inhibitors.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = SessionAction)]
pub struct Action {
    /// Which action.
    pub kind: SessionActionKind,
}

impl FunctionOver<SessionState> for Action {
    const READS: &'static [PropertyId] = &[SessionState::ACTIONS];

    fn answer_over(&self, state: &SessionState, (): &()) -> SessionAction {
        state
            .actions
            .iter()
            .find(|action| action.id == self.kind)
            .cloned()
            .unwrap_or(SessionAction {
                id: self.kind,
                permission: SessionPermission::No,
                inhibitors: Vec::new(),
            })
    }
}

/// Asks logind to take the action `action-id`. Not checked against `actions`: logind decides, and
/// an action it refuses is logged and does nothing. A blocked action (see
/// `SessionAction.inhibitors`) asks polkit for `-ignore-inhibit`, by default the administrator's
/// password, through the session's agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, atria_core::definition::Action)]
#[action(command, no_wait)]
pub struct Perform {
    /// The action to take.
    pub action_id: SessionActionKind,
}

#[cfg(test)]
mod tests {
    use atria_core::definition::Value;

    use super::*;

    #[test]
    fn every_action_survives_its_value() {
        for action in SessionActionKind::ALL {
            assert_eq!(
                SessionActionKind::from_value(&action.to_value()),
                Some(action)
            );
        }
        assert_eq!(
            SessionActionKind::from_value(&Value::variant("SessionActionKind", "lock")),
            None
        );
        assert_eq!(
            SessionActionKind::from_value(&Value::variant("AudioDirection", "reboot")),
            None
        );
        assert_eq!(SessionActionKind::from_value(&Value::Bool(true)), None);
    }

    #[test]
    fn loginds_answers_are_a_permission() {
        let permission = |answer| SessionPermission::of_answer(answer);
        assert_eq!(permission("yes"), SessionPermission::Yes);
        for asks in [
            "challenge",
            "inhibitor-blocked",
            "challenge-inhibitor-blocked",
        ] {
            assert_eq!(permission(asks), SessionPermission::Authenticate, "{asks}");
        }
        for refused in ["no", "na", "", "maybe"] {
            assert_eq!(permission(refused), SessionPermission::No, "{refused}");
        }
    }

    #[test]
    fn an_action_is_found_by_its_kind_and_missing_ones_are_not_permitted() {
        let state = SessionState {
            actions: vec![SessionAction {
                id: SessionActionKind::Reboot,
                permission: SessionPermission::Authenticate,
                inhibitors: Vec::new(),
            }],
        };
        let ask = |kind| Action { kind }.answer_over(&state, &());
        assert_eq!(
            ask(SessionActionKind::Reboot).permission,
            SessionPermission::Authenticate
        );
        let missing = ask(SessionActionKind::Suspend);
        assert_eq!(
            (missing.id, missing.permission),
            (SessionActionKind::Suspend, SessionPermission::No)
        );
    }
}
