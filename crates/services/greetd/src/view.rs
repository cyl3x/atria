//! What the `Greetd` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`GreetdState`] onto them, and the actions a config calls.

use atria_core::Secret;
use atria_core::actor::Failure as Refusal;
use atria_core::definition::{Action, Project, Shape, View, failure_reason};

use crate::{
    Failure, FailureKind, GreetdState, Notice, NoticeKind, PromptKind, Remembered, Stage, User,
};

/// Where the login stands. Whether greetd is working (checking an answer, starting the session, or
/// waiting for a PAM module that waits itself, such as one for a security key's touch) is
/// `login-attempt`, which says why a login failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub enum GreetdPhase {
    /// PAM asks nothing and has accepted nobody: before a login, while greetd works on one
    /// (`user-id` names whom, and `notices` say what PAM said), and after it failed or was
    /// cancelled (a new `login` tries again).
    #[default]
    Idle,
    /// PAM asks `prompt`; `answer` answers it.
    Prompt,
    /// PAM accepted the user; `start` starts a session.
    Authenticated,
    /// greetd starts the session once the greeter has exited, which the shell does by quitting.
    Started,
}

/// A user to log in as.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct GreetdUser {
    /// The login name `login` takes.
    pub id: String,
    /// The name to show: the account's full name, or its login name.
    pub name: String,
    /// The user's picture, a file's path for `Images.contain`; empty while `!has-avatar`.
    #[shape(has_doc = "Whether the user has a picture.")]
    pub avatar: Option<String>,
    /// The `id` of the session this user started last, a login that wasn't started with
    /// `remember` false; empty while `!has-last-session-id`.
    #[shape(
        has_doc = "Whether this user has a remembered session that is still in `sessions`. A config preselects it when the user is chosen."
    )]
    pub last_session_id: Option<String>,
}

/// A Wayland session to start.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct GreetdSession {
    /// The session's id, which `start` takes.
    pub id: String,
    /// The name to show, such as `Sway`.
    pub name: String,
}

/// Why the conversation failed: what `Greetd.login-attempt` says when it has failed.
#[failure_reason(
    failed = "It didn't work: greetd failed, such as in starting the session. `detail` is greetd's description.",
    unavailable = "The service isn't running, or greetd went away while it worked.",
    not_allowed = "A session is starting already, and takes no new login.",
    invalid = "The login names nobody: an empty user."
)]
pub enum GreetdFailureReason {
    /// Authentication refused: a wrong password, an expired or locked account. `detail` is
    /// greetd's description, such as PAM's `Authentication failure`.
    WrongSecret,
    /// `cancel` ended the login. It is not a failure to show.
    Cancelled,
}

/// Something PAM said during the login that needs no answer.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct GreetdNotice {
    /// Whether it reports a problem, such as a locked account, rather than what to do next.
    pub error: bool,
    /// The message.
    pub text: String,
}

/// Logging in through greetd, for a greeter config: the users and sessions to choose from, and the
/// login as PAM asks its questions.
///
/// The shell quits once greetd accepted a session, so greetd can start it.
///
/// `user-id` and `prompt` are empty outside the phases that give them meaning, and `phase` says
/// which. A question PAM leaves blank is a `prompt` phase with an empty `prompt`.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Greetd",
    availability,
    available_doc = "Whether the shell runs under greetd and reaches it. While it doesn't, the rest is empty: `phase` is `idle`, and so are the users and sessions."
)]
pub struct GreetdView {
    /// Where the login is.
    pub phase: GreetdPhase,
    /// The user a login is under way for, from `login` until it fails or is cancelled; empty
    /// otherwise.
    pub user_id: String,
    /// PAM's question while `prompt`, such as `Password:`.
    pub prompt: String,
    /// Whether the answer to `prompt` is hidden, as a password's is.
    pub prompt_secret: bool,
    /// What PAM said during the login, oldest first: what a security key or a second factor asks
    /// for, or why an account is locked. Kept when the login fails.
    #[view(by_position)]
    pub notices: Vec<GreetdNotice>,
    /// The users to choose from, by uid: accounts with a login shell and a uid from 1000 to 60000.
    #[view(key = id)]
    pub users: Vec<GreetdUser>,
    /// The Wayland sessions to choose from, by name.
    #[view(key = id)]
    pub sessions: Vec<GreetdSession>,
    /// The `id` of the user of the last remembered login, which a config preselects; empty while
    /// `!has-remembered-user-id`. Each user's own session is `last-session-id` in `users`.
    #[view(
        has_doc = "Whether a login that started a session is remembered, and its user is still in `users`."
    )]
    pub remembered_user_id: Option<String>,
}

/// Begins a login for `user-id`, ending the one under way. A `password` answers PAM's first
/// hidden question, so it may be typed before PAM asks; with an empty one, PAM's questions
/// show as `prompt`. Any name may log in, also one not in `users`.
///
/// Its attempt (`login-attempt`) is the whole conversation's: `busy` while greetd works, whether on
/// the login, an `answer` or a `start`; `done` once greetd waits for the user (a question, or an
/// accepted user) or accepted the session; `failed` with `wrong-secret` for a wrong password or a
/// locked account, `failed` for another error of greetd (`detail` is greetd's description),
/// `cancelled` once `cancel` ended the login (not a failure to show), `invalid` without a user and
/// `not-allowed` once a session is starting. A new `login` replaces it.
#[derive(Debug, Action)]
#[action(command, no_wait, target = none, attempt)]
pub struct Login {
    /// Whom to log in.
    pub user_id: String,
    /// The answer to PAM's first hidden question; empty for none.
    pub password: Secret,
}

/// Answers `prompt`. It does nothing without a question. What it leads to is `login-attempt`:
/// a call begins the login's attempt again at once, and one that does nothing ends it as the
/// login stands.
#[derive(Debug, Action)]
#[action(command, no_wait, repeat, reports = Login)]
pub struct Answer {
    /// The answer.
    pub text: Secret,
}

/// Starts the session `session-id` once the user is authenticated: at once if they are, else
/// as soon as PAM accepts them, so it may follow `login` right away. With `remember`,
/// greetd's acceptance makes the user the `remembered-user-id` and the session their
/// `last-session-id`; without, nothing is remembered, as for a login by a controller's PIN that
/// the keyboard's next one shouldn't follow. It does nothing without a login under way or for a
/// `session-id` that isn't in `sessions`. What it leads to is `login-attempt`, which stays `busy`
/// until greetd has accepted the session; a call begins it again at once, and one that does
/// nothing ends it as the login stands.
#[derive(Debug, Action)]
#[action(command, no_wait, repeat, reports = Login)]
pub struct Start {
    /// The session's id.
    pub session_id: String,
    /// Whether the login is remembered.
    pub remember: bool,
}

/// Ends the login under way.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct Cancel;

impl Project<GreetdState> for GreetdView {
    fn project(state: &GreetdState, (): &()) -> Self {
        let (phase, user, prompt) = match &state.login {
            Stage::Idle | Stage::Failed { .. } => (GreetdPhase::Idle, None, None),
            Stage::Busy { user } => (GreetdPhase::Idle, Some(user), None),
            Stage::Prompt { user, prompt } => (GreetdPhase::Prompt, Some(user), Some(prompt)),
            Stage::Authenticated { user } => (GreetdPhase::Authenticated, Some(user), None),
            Stage::Started { user, .. } => (GreetdPhase::Started, Some(user), None),
        };
        Self {
            phase,
            user_id: user.map_or_else(String::new, |user| user.0.clone()),
            prompt: prompt.map_or_else(String::new, |prompt| prompt.text.clone()),
            prompt_secret: prompt.is_some_and(|prompt| prompt.kind == PromptKind::Secret),
            notices: state.notices.iter().map(shown_notice).collect(),
            users: state
                .users
                .iter()
                .map(|user| shown_user(user, &state.remembered))
                .collect(),
            sessions: state
                .sessions
                .iter()
                .map(|session| GreetdSession {
                    id: session.id.0.clone(),
                    name: session.name.clone(),
                })
                .collect(),
            remembered_user_id: state.remembered.user.as_ref().map(|name| name.0.clone()),
        }
    }
}

/// Why a call ended as `failure` says, in the words of the failure reasons.
pub(crate) fn failure_of(failure: &Failure) -> Refusal<GreetdFailureReason> {
    let reason = match failure.kind {
        FailureKind::Auth => GreetdFailureReason::WrongSecret,
        FailureKind::Error => GreetdFailureReason::Failed,
    };
    Refusal::new(reason, failure.message.clone())
}

fn shown_notice(notice: &Notice) -> GreetdNotice {
    GreetdNotice {
        error: notice.kind == NoticeKind::Error,
        text: notice.text.clone(),
    }
}

fn shown_user(user: &User, remembered: &Remembered) -> GreetdUser {
    GreetdUser {
        last_session_id: remembered
            .session_of(&user.name)
            .map(|session| session.0.clone()),
        id: user.name.0.clone(),
        name: user.label.clone(),
        avatar: user
            .avatar
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use atria_core::actor::ActionType as _;
    use atria_core::definition::{Callback as _, Service as _, Value, check_generated};

    use crate::{Greetd, LastSession, Prompt, Session, SessionId, UserName};

    use super::*;

    fn state(login: Stage) -> GreetdState {
        GreetdState {
            login,
            notices: vec![
                Notice {
                    kind: NoticeKind::Info,
                    text: "Touch your security key".into(),
                },
                Notice {
                    kind: NoticeKind::Error,
                    text: "Account locked".into(),
                },
            ],
            users: vec![
                User {
                    name: alice(),
                    label: "Alice Liddell".into(),
                    avatar: Some(PathBuf::from("/var/lib/AccountsService/icons/alice")),
                },
                User {
                    name: UserName("bob".into()),
                    label: "bob".into(),
                    avatar: None,
                },
            ],
            sessions: vec![Session {
                id: SessionId("sway".into()),
                name: "Sway".into(),
                command: "sway".into(),
                desktop_names: vec!["sway".into()],
            }],
            remembered: Remembered {
                user: Some(UserName("bob".into())),
                sessions: vec![LastSession {
                    user: UserName("bob".into()),
                    session: SessionId("sway".into()),
                }],
            },
        }
    }

    fn alice() -> UserName {
        UserName("alice".into())
    }

    fn prompt() -> Stage {
        Stage::Prompt {
            user: alice(),
            prompt: Prompt {
                kind: PromptKind::Secret,
                text: "Password:".into(),
            },
        }
    }

    fn failed() -> Stage {
        Stage::Failed {
            user: alice(),
            failure: Failure {
                kind: FailureKind::Auth,
                message: "Authentication failure".into(),
            },
        }
    }

    fn shown(login: Stage) -> GreetdView {
        GreetdView::project(&state(login), &())
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Greetd::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_prompt_shows_with_its_kind_and_a_failed_login_is_idle_and_nobodys() {
        let prompted = shown(prompt());
        assert_eq!(prompted.phase, GreetdPhase::Prompt);
        assert_eq!(prompted.user_id, "alice");
        assert_eq!(prompted.prompt, "Password:");
        assert!(prompted.prompt_secret);

        let failed = shown(failed());
        assert_eq!(failed.phase, GreetdPhase::Idle);
        assert_eq!(failed.user_id, "");
        assert_eq!(failed.prompt, "");
    }

    #[test]
    fn a_failure_is_shown_by_its_kind_with_greetds_words() {
        let refused = failure_of(&Failure {
            kind: FailureKind::Auth,
            message: "Authentication failure".into(),
        });
        assert_eq!(refused.reason, GreetdFailureReason::WrongSecret);
        assert_eq!(refused.detail, "Authentication failure");
        let other = failure_of(&Failure {
            kind: FailureKind::Error,
            message: "the session didn't start".into(),
        });
        assert_eq!(other.reason, GreetdFailureReason::Failed);
        assert_eq!(other.detail, "the session didn't start");
    }

    #[test]
    fn every_login_has_its_phase_and_user() {
        let started = Stage::Started {
            user: alice(),
            session: SessionId("sway".into()),
        };
        for (login, phase, user) in [
            (Stage::Idle, GreetdPhase::Idle, ""),
            // greetd works on a login: its attempts are busy, and the user is named
            (Stage::Busy { user: alice() }, GreetdPhase::Idle, "alice"),
            (failed(), GreetdPhase::Idle, ""),
            (
                Stage::Authenticated { user: alice() },
                GreetdPhase::Authenticated,
                "alice",
            ),
            (started, GreetdPhase::Started, "alice"),
        ] {
            let view = shown(login.clone());
            assert_eq!(view.phase, phase, "{login:?}");
            assert_eq!(view.user_id, user, "{login:?}");
        }
    }

    #[test]
    fn the_lists_and_the_remembered_choice_show() {
        let view = shown(Stage::Idle);
        assert_eq!(
            view.notices,
            vec![
                GreetdNotice {
                    error: false,
                    text: "Touch your security key".into(),
                },
                GreetdNotice {
                    error: true,
                    text: "Account locked".into(),
                },
            ]
        );
        assert_eq!(
            view.users,
            vec![
                GreetdUser {
                    id: "alice".into(),
                    name: "Alice Liddell".into(),
                    avatar: Some("/var/lib/AccountsService/icons/alice".into()),
                    last_session_id: None,
                },
                GreetdUser {
                    id: "bob".into(),
                    name: "bob".into(),
                    avatar: None,
                    last_session_id: Some("sway".into()),
                },
            ]
        );
        assert_eq!(
            view.sessions,
            vec![GreetdSession {
                id: "sway".into(),
                name: "Sway".into(),
            }]
        );
        assert_eq!(view.remembered_user_id.as_deref(), Some("bob"));

        let mut forgotten = state(Stage::Idle);
        forgotten.remembered = Remembered::default();
        let view = GreetdView::project(&forgotten, &());
        assert_eq!(view.remembered_user_id, None);
        assert!(view.users.iter().all(|user| user.last_session_id.is_none()));
    }

    #[test]
    fn the_actions_read_their_arguments_in_the_callbacks_order() {
        let login = Login::parse(&[Value::from("alice"), Value::from("hunter2")], None).unwrap();
        assert_eq!(login.user_id, "alice");
        assert_eq!(login.password.expose(), "hunter2");
        let answer = Answer::parse(&[Value::from("123456")], None).unwrap();
        assert_eq!(answer.text.expose(), "123456");
        let start = Start::parse(&[Value::from("sway"), Value::Bool(false)], None).unwrap();
        assert_eq!(start.session_id, "sway");
        assert!(!start.remember);
    }

    #[test]
    fn an_action_with_a_password_is_not_in_its_debug_output() {
        let login = Login {
            user_id: "alice".into(),
            password: Secret::from("hunter2"),
        };
        assert!(!format!("{login:?}").contains("hunter2"));
        let answer = Answer {
            text: Secret::from("hunter2"),
        };
        assert!(!format!("{answer:?}").contains("hunter2"));
    }

    #[test]
    fn every_action_is_dropped_while_the_service_is_unavailable() {
        for waits in [Login::WAITS, Answer::WAITS, Start::WAITS, Cancel::WAITS] {
            assert!(!waits, "a password that waited through a restart is stale");
        }
    }
}
