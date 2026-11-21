//! The published state: where the login stands and what PAM said during it, the users and sessions
//! to choose from, and the choice remembered from the last login.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A user's login name, as greetd and PAM know it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UserName(pub String);

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A session's desktop file id: the file's name without `.desktop`, such as `sway`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SessionId(pub String);

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A user to log in as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    /// The login name, which [`Login`](crate::Login) takes.
    pub name: UserName,
    /// The name to show: the account's full name (the first field of its GECOS), or its login name
    /// where that's empty.
    pub label: String,
    /// The picture `AccountsService` keeps for the user, a file named like the user in its icons
    /// directory; `None` without one.
    pub avatar: Option<PathBuf>,
}

/// A Wayland session to start, from its desktop file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// The desktop file's id, which [`Start`](crate::Start) takes.
    pub id: SessionId,
    /// The name to show, the desktop file's `Name`.
    pub name: String,
    /// What greetd runs, through `sh -c`: the desktop file's `Exec` without its field codes.
    pub command: String,
    /// The desktop file's `DesktopNames`, which become the session's `XDG_CURRENT_DESKTOP`.
    pub desktop_names: Vec<String>,
}

/// Where the login stands. Every state but `Idle` names the user the login is for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Stage {
    /// No login under way.
    #[default]
    Idle,
    /// greetd is working: checking an answer, starting the session, or waiting for a PAM module
    /// that waits itself, such as one for a security key's touch. The
    /// [`notices`](GreetdState::notices) say what PAM said meanwhile.
    Busy {
        /// The user logging in.
        user: UserName,
    },
    /// PAM asks a question, which [`Answer`](crate::Answer) answers.
    Prompt {
        /// The user logging in.
        user: UserName,
        /// The question.
        prompt: Prompt,
    },
    /// PAM accepted the user; [`Start`](crate::Start) starts a session.
    Authenticated {
        /// The user logged in.
        user: UserName,
    },
    /// greetd starts the session once the greeter has exited, which it now should. Final: the
    /// service takes no more logins.
    Started {
        /// The user logged in.
        user: UserName,
        /// The session greetd starts.
        session: SessionId,
    },
    /// The login failed. A new [`Login`](crate::Login) tries again.
    Failed {
        /// The user whose login failed.
        user: UserName,
        /// Why.
        failure: Failure,
    },
}

/// A question PAM asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Whether the answer shows as typed.
    pub kind: PromptKind,
    /// The question, such as `Password:`, trimmed.
    pub text: String,
}

/// Whether the answer to a [`Prompt`] shows as typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// The answer may show, such as a user name or a one-time code.
    Visible,
    /// The answer is hidden, such as a password.
    Secret,
}

/// Something PAM said during the login that needs no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Whether it reports a problem.
    pub kind: NoticeKind,
    /// The message, trimmed: `Touch your security key`, `Account locked for 10 minutes`.
    pub text: String,
}

/// Whether a [`Notice`] reports a problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// Information, such as what to do next.
    Info,
    /// A problem, often explaining the failure that follows better than the failure does.
    Error,
}

/// Why a login failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// Whether authentication refused the user.
    pub kind: FailureKind,
    /// greetd's description, such as PAM's `Authentication failure`.
    pub message: String,
}

/// Whether a [`Failure`] is a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// Authentication refused: a wrong password, an expired or locked account.
    Auth,
    /// Something else failed, such as greetd starting the session.
    Error,
}

/// The session a user started last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastSession {
    /// The user.
    pub user: UserName,
    /// The session the user's last remembered login started.
    pub session: SessionId,
}

/// What logins that started a session left behind: the last user, and each user's own last
/// session. Saved to a file, so it serialises.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Stored")]
pub struct Remembered {
    /// The user of the last remembered login, `None` when nothing is remembered or the user isn't
    /// listed.
    pub user: Option<UserName>,
    /// The last session of each user, the most recent login first, one entry per user and at most
    /// [`Remembered::USERS`]. Sessions that aren't listed are left out.
    pub sessions: Vec<LastSession>,
}

/// A remembered file as it is on disk. Reading it again through [`Remembered::remember`] keeps
/// one entry per user and the bound, whatever an edited file says.
#[derive(Deserialize)]
struct Stored {
    user: Option<UserName>,
    #[serde(default)]
    sessions: Vec<LastSession>,
}

impl From<Stored> for Remembered {
    fn from(stored: Stored) -> Self {
        let mut remembered = Self::default();
        // oldest first, so the most recent entry of a user ends up in front
        for entry in stored.sessions.into_iter().rev() {
            remembered.remember(entry.user, entry.session);
        }
        remembered.user = stored.user;
        remembered
    }
}

impl Remembered {
    /// How many users keep a session.
    pub const USERS: usize = 16;

    /// The session `user` started last, if one is remembered.
    #[must_use]
    pub fn session_of(&self, user: &UserName) -> Option<&SessionId> {
        self.sessions
            .iter()
            .find(|entry| entry.user == *user)
            .map(|entry| &entry.session)
    }

    /// Makes `user` the last user and `session` theirs, replacing their earlier one and pushing
    /// the least recent user out beyond [`Remembered::USERS`].
    pub(crate) fn remember(&mut self, user: UserName, session: SessionId) {
        self.sessions.retain(|entry| entry.user != user);
        self.sessions.insert(
            0,
            LastSession {
                user: user.clone(),
                session,
            },
        );
        self.sessions.truncate(Self::USERS);
        self.user = Some(user);
    }
}

/// The greetd service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GreetdState {
    /// Where the login stands.
    pub login: Stage,
    /// What PAM said during the current login, oldest first; emptied when the next one begins or
    /// it's cancelled. Kept when the login fails, as an error notice often explains the failure.
    pub notices: Vec<Notice>,
    /// The users to choose from: accounts in the uid range with a login shell, by uid.
    pub users: Vec<User>,
    /// The Wayland sessions to choose from, by name.
    pub sessions: Vec<Session>,
    /// What the logins that started a session left behind.
    pub remembered: Remembered,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str) -> UserName {
        UserName(name.into())
    }

    fn session(id: &str) -> SessionId {
        SessionId(id.into())
    }

    #[test]
    fn a_user_keeps_one_session_and_the_latest_login_comes_first() {
        let mut remembered = Remembered::default();
        remembered.remember(user("alice"), session("sway"));
        remembered.remember(user("bob"), session("niri"));
        remembered.remember(user("alice"), session("steam"));
        assert_eq!(remembered.user, Some(user("alice")));
        assert_eq!(
            remembered.session_of(&user("alice")),
            Some(&session("steam"))
        );
        assert_eq!(remembered.session_of(&user("bob")), Some(&session("niri")));
        assert_eq!(remembered.session_of(&user("carol")), None);
        assert_eq!(remembered.sessions.len(), 2);
    }

    #[test]
    fn the_least_recent_users_fall_out_beyond_the_bound() {
        let mut remembered = Remembered::default();
        for number in 0..Remembered::USERS + 4 {
            remembered.remember(user(&format!("user{number}")), session("sway"));
        }
        assert_eq!(remembered.sessions.len(), Remembered::USERS);
        assert_eq!(remembered.session_of(&user("user0")), None);
        assert!(remembered.session_of(&user("user4")).is_some());
        assert_eq!(
            remembered.user,
            Some(user(&format!("user{}", Remembered::USERS + 3)))
        );
    }

    #[test]
    fn a_file_with_more_entries_than_the_bound_keeps_the_most_recent() {
        let entries: Vec<String> = (0..Remembered::USERS + 4)
            .map(|number| format!(r#"{{"user":"user{number}","session":"sway"}}"#))
            .collect();
        let json = format!(r#"{{"user":"user0","sessions":[{}]}}"#, entries.join(","));
        let remembered: Remembered = serde_json::from_str(&json).unwrap();
        // the file lists the most recent first
        assert_eq!(remembered.sessions.len(), Remembered::USERS);
        assert!(remembered.session_of(&user("user0")).is_some());
        assert_eq!(remembered.session_of(&user("user16")), None);
    }
}
