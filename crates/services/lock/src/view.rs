//! What the `Lock` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`LockState`] onto them, and the actions a config calls.

use std::time::Duration;

use atria_core::Secret;
use atria_core::actor::Failure;
use atria_core::definition::{Action, PamNotice, Project, Shape, View, failure_reason};

use crate::state::{MessageKind, MethodState, MethodStatus, Notice};
use crate::{LockFailure, LockPhase, LockState};

/// Why a lock or an answer failed: what `Lock.lock-attempt` and `Lock.answer-attempt` say when
/// they have failed.
#[failure_reason(
    failed = "It didn't work, and the service doesn't say why.",
    unavailable = "The service isn't running, or went away while it checked.",
    not_allowed = "The lock takes no answer or lock request now: the session isn't locked, is being unlocked, or the machine sleeps, or a wait after wrong answers isn't over.",
    timed_out = "The check didn't end by its deadline. Every service's reasons start with it."
)]
pub enum LockFailureReason {
    /// The answer was refused: PAM said authentication failed, the account is locked, or the user
    /// isn't known.
    WrongSecret,
    /// Authentication couldn't be carried out: PAM broke, or the method didn't run. `detail` is
    /// PAM's last message where it said one.
    Error,
    /// The compositor refused to lock, as it does while another client holds a lock, or the
    /// config has no `LockWindow`.
    Refused,
}

impl From<LockFailure> for LockFailureReason {
    fn from(failure: LockFailure) -> Self {
        match failure {
            LockFailure::WrongSecret => Self::WrongSecret,
            LockFailure::Error => Self::Error,
            LockFailure::TimedOut => Self::TimedOut,
            LockFailure::Refused => Self::Refused,
        }
    }
}

/// Why `failure` ended an attempt, in the words of the failure reasons; `said` is PAM's last
/// message, which explains an error better than the service can.
pub(crate) fn failure_of(failure: LockFailure, said: Option<&str>) -> Failure<LockFailureReason> {
    let detail = match failure {
        LockFailure::WrongSecret => "the answer was refused",
        LockFailure::Error => said.unwrap_or("the answer couldn't be checked"),
        LockFailure::TimedOut => "the check took too long",
        LockFailure::Refused => "the compositor refused to lock",
    };
    Failure::new(failure.into(), detail)
}

impl From<&Notice> for PamNotice {
    fn from(notice: &Notice) -> Self {
        Self {
            error: notice.kind == MessageKind::Error,
            text: notice.text.clone(),
        }
    }
}

/// One passive authentication method, such as a fingerprint reader.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
#[shape(name = "LockMethod")]
pub struct LockMethodView {
    /// The method's name, as `settings.toml` gives it.
    pub id: String,
    /// What to call it on screen.
    pub label: String,
    /// Where it stands.
    pub state: MethodState,
    /// Its last PAM message, such as "place your finger on the reader", one line of at most 200
    /// characters; kept while the method is `paused`, cleared when its next conversation starts
    /// and when the lock ends.
    #[shape(has_doc = "Whether the method has a message.")]
    pub message: Option<PamNotice>,
}

impl From<&MethodStatus> for LockMethodView {
    fn from(status: &MethodStatus) -> Self {
        Self {
            id: status.id.clone(),
            label: status.label.clone(),
            state: status.state,
            message: status.message.as_ref().map(PamNotice::from),
        }
    }
}

/// Locking the session and unlocking it through the authentication methods the administrator set
/// up, for a config with a `LockWindow`. The compositor locks the session when `phase` becomes
/// `locking`, shows only the `LockWindow`s while it's `locked`, and unlocks once a method's
/// authentication succeeds: nothing else unlocks, and no action of this global does.
///
/// Every lock has one typed method, the password, and may have passive ones (a fingerprint reader,
/// a camera, a security key). The typed method starts when `answer` first sends text, so nothing
/// runs for it before that; its PAM stack asks `prompt` and may ask again (a code after the
/// password), and `answer` answers each question. Passive methods run while the session is locked,
/// whether or not a window shows them; `methods` is for showing their state. The first method
/// that authenticates unlocks the session and ends the others.
///
/// The methods are `[atria.lock.methods.<id>]` in `settings.toml`: `label`, `passive` and
/// `pam-service` (`atria-lock` for the typed method `password`, `atria-lock-<id>` for another by
/// default). Exactly one method is typed, and at most eight are set. A passive method's PAM stack
/// must not use `pam_faillock`: the conversations nobody is at would count toward locking the
/// password out, so such a method is unavailable. The NixOS module installs the PAM services.
///
/// A lock window's password field should be a `SecretField`, which clears after 10 s without an
/// edit, and should be cleared whenever `phase` leaves `locked` and disabled while
/// `keyboard-elsewhere`: an answer that was typed and not sent would otherwise sit in a field on a
/// screen anyone can walk up to.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is a property of the global a lock window reads"
)]
#[view(
    global = "Lock",
    availability,
    needed_with = "LockWindow",
    available_doc = "Whether the service runs and can authenticate: its helper `atria-lock-auth` is beside the shell's binary and the PAM service of the typed method is installed. While it doesn't, `lock` and `answer` do nothing, so the session is never locked without a way to unlock it, and `phase` stays what it was. Its `availability` is `not-configured` while the PAM service `atria-lock` is missing (a file `/etc/pam.d/atria-lock`; on NixOS, `programs.atria.enable = true` installs it); until then nothing locks."
)]
pub struct LockView {
    /// Where the lock is.
    pub phase: LockPhase,
    /// Whether the session is locked: `phase` is `locked` or `unlocking`. `LockWindow`s show
    /// while `phase` isn't `unlocked`.
    pub locked: bool,
    /// Whether the typed method is checking what `answer` sent. PAM may take seconds (it delays
    /// after a refusal); answers sent meanwhile are dropped.
    pub checking: bool,
    /// Whether the typed method waits at a later question than its first, such as a code after
    /// the password: `prompt` says which, and `answer` answers it. False before the first
    /// answer and while `checking`.
    pub awaiting: bool,
    /// How many answers were refused or couldn't be checked since the session locked.
    pub failures: u32,
    /// Whether another client has the keyboard while the session is locked. What is typed goes to
    /// that client, so a lock window disables its field and says so while this is true. The
    /// runtime takes the keyboard back by making the lock surface again, up to three times per
    /// lock, and this turns false when a lock surface has it.
    pub keyboard_elsewhere: bool,
    /// How long `answer` refuses text still: after five wrong answers in a lock the service
    /// waits 30 s, which doubles with each wrong one after, up to ten minutes, and a new lock
    /// starts over. Zero while answers are taken. It is the time left when the state was
    /// published and isn't counted down: the state is published again when the wait is over, so a
    /// lock window shows it as text and enables its field when it is zero.
    pub retry_in: Duration,
    /// Whether text sent with `answer` would be taken now: `phase` is `locked`, nothing is
    /// `checking`, no wait after wrong answers is left, and no other client has the keyboard. A
    /// lock window enables its field while this is true.
    pub answerable: bool,
    /// The typed method's question, such as `Password:`; its own label before it asks anything.
    pub prompt: String,
    /// Whether the answer to `prompt` is hidden, as a password's is.
    pub prompt_secret: bool,
    /// What the typed method's modules said during the attempt, newest first, such as that an
    /// account is locked for ten minutes, each one line of at most 200 characters. Kept after a
    /// failure and cleared when the next attempt begins.
    #[view(by_position)]
    pub notices: Vec<PamNotice>,
    /// The passive methods, by name, for showing how each stands.
    #[view(key = id, watched)]
    pub methods: Vec<LockMethodView>,
}

/// Locks the session, once the service is available and the config has a `LockWindow`; the same as
/// `loginctl lock-session` and a suspend do. Its attempt (`lock-attempt`) is `busy` until the
/// compositor has locked, then `done`, or `failed` as `refused` where it won't lock, and as
/// `not-allowed` while the session is being unlocked. It is `done` at once while locked.
#[derive(Debug, Action)]
#[action(command, no_wait, target = none, attempt)]
pub struct Lock;

/// Sends `text` to the typed method: it starts the method, which asks PAM, or answers the
/// question it waits at (`awaiting`). Accepted by PAM, it unlocks the session. Its attempt
/// (`answer-attempt`) is `busy` while PAM checks, then `done` once PAM accepted or asks a further
/// question, or `failed`: `wrong-secret` for a refusal, `error` for a check that couldn't be
/// made, `not-allowed` unless `answerable` is true or the method is `awaiting`; an empty `text`
/// that isn't taken is `done` and does nothing. The text isn't kept, logged, or put in any state:
/// clear the field that held it.
#[derive(Debug, Action)]
#[action(command, no_wait, target = none, attempt)]
pub struct Answer {
    /// The text to send.
    pub text: Secret,
}

impl Project<LockState> for LockView {
    fn project(state: &LockState, (): &()) -> Self {
        Self {
            phase: state.phase,
            locked: matches!(state.phase, LockPhase::Locked | LockPhase::Unlocking),
            checking: state.checking,
            awaiting: state.awaiting,
            failures: state.failures,
            keyboard_elsewhere: state.keyboard_elsewhere,
            retry_in: state.retry_in,
            answerable: state.phase == LockPhase::Locked
                && !state.checking
                && !state.keyboard_elsewhere
                && state.retry_in.is_zero(),
            prompt: state.prompt.label.clone(),
            prompt_secret: !state.prompt.echo,
            notices: state.notices.iter().rev().map(PamNotice::from).collect(),
            methods: state.methods.iter().map(LockMethodView::from).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::actor::ActionType as _;
    use atria_core::definition::{Callback as _, Service as _, Value, check_generated};

    use super::*;
    use crate::Lock as Service;
    use crate::state::Prompt;

    fn state() -> LockState {
        LockState {
            phase: LockPhase::Locked,
            checking: false,
            awaiting: true,
            failure: Some(LockFailure::Refused),
            failures: 3,
            keyboard_elsewhere: false,
            retry_in: Duration::from_secs(30),
            prompt: Prompt {
                label: "Code: ".to_owned(),
                echo: true,
            },
            notices: vec![
                Notice {
                    kind: MessageKind::Info,
                    text: "Touch your key".to_owned(),
                },
                Notice {
                    kind: MessageKind::Error,
                    text: "The account is locked".to_owned(),
                },
            ],
            methods: vec![MethodStatus {
                id: "fingerprint".to_owned(),
                label: "Fingerprint".to_owned(),
                state: MethodState::Paused,
                message: Some(Notice {
                    kind: MessageKind::Info,
                    text: "Place your finger".to_owned(),
                }),
            }],
        }
    }

    fn shown(state: &LockState) -> LockView {
        LockView::project(state, &())
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Service::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn the_state_is_shown_as_it_is() {
        for phase in [
            LockPhase::Unlocked,
            LockPhase::Locking,
            LockPhase::Locked,
            LockPhase::Unlocking,
        ] {
            let view = shown(&LockState { phase, ..state() });
            assert_eq!(view.phase, phase);
            assert_eq!(
                view.locked,
                matches!(phase, LockPhase::Locked | LockPhase::Unlocking)
            );
            assert_eq!(view.failures, 3);
            assert_eq!(view.retry_in, Duration::from_secs(30));
            assert_eq!(view.prompt, "Code: ");
            assert!(!view.prompt_secret, "a visible question");
            assert_eq!(
                view.notices,
                [
                    PamNotice {
                        error: true,
                        text: "The account is locked".to_owned()
                    },
                    PamNotice {
                        error: false,
                        text: "Touch your key".to_owned()
                    },
                ],
                "newest first"
            );
            assert_eq!(view.methods.len(), 1);
            assert_eq!(view.methods[0].state, MethodState::Paused);
            assert_eq!(
                view.methods[0].message,
                Some(PamNotice {
                    error: false,
                    text: "Place your finger".to_owned()
                })
            );
        }
    }

    #[test]
    fn an_answer_is_accepted_only_while_locked_and_nothing_stands_in_the_way() {
        let accepts = |state: LockState| shown(&state).answerable;
        let open = |phase| LockState {
            phase,
            ..LockState::default()
        };
        for phase in [
            LockPhase::Unlocked,
            LockPhase::Locking,
            LockPhase::Unlocking,
        ] {
            assert!(!accepts(open(phase)), "{phase:?}");
        }
        assert!(accepts(open(LockPhase::Locked)));
        let locked = open(LockPhase::Locked);
        assert!(!accepts(LockState {
            checking: true,
            ..locked.clone()
        }));
        assert!(!accepts(LockState {
            keyboard_elsewhere: true,
            ..locked.clone()
        }));
        assert!(!accepts(LockState {
            retry_in: Duration::from_secs(1),
            ..locked.clone()
        }));
        assert!(
            accepts(LockState {
                awaiting: true,
                failure: Some(LockFailure::WrongSecret),
                failures: 2,
                ..locked
            }),
            "a later question takes an answer as the first does"
        );
    }

    #[test]
    fn the_session_is_unlocked_before_the_first_state() {
        let view = shown(&LockState::default());
        assert_eq!(view.phase, LockPhase::Unlocked);
        assert!(!view.locked && !view.answerable);
        assert!(view.prompt_secret);
        assert!(view.methods.is_empty() && view.notices.is_empty());
    }

    #[test]
    fn a_failure_is_shown_by_its_reason_and_pams_words_explain_an_error() {
        for (failure, reason) in [
            (LockFailure::WrongSecret, LockFailureReason::WrongSecret),
            (LockFailure::Error, LockFailureReason::Error),
            (LockFailure::TimedOut, LockFailureReason::TimedOut),
            (LockFailure::Refused, LockFailureReason::Refused),
        ] {
            let shown = failure_of(failure, None);
            assert_eq!(shown.reason, reason);
            assert_ne!(shown.detail, "");
        }
        let said = failure_of(LockFailure::Error, Some("The account is locked"));
        assert_eq!(said.detail, "The account is locked");
        let wrong = failure_of(LockFailure::WrongSecret, Some("ignored"));
        assert_eq!(wrong.detail, "the answer was refused");
    }

    #[test]
    fn the_surface_has_no_action_that_unlocks_and_drops_them_while_unavailable() {
        const { assert!(!Lock::WAITS) };
        const { assert!(!Answer::WAITS) };
        let answer = Answer::parse(&[Value::from("123456")], None).unwrap();
        assert_eq!(answer.text.expose(), "123456");
    }

    #[test]
    fn an_answer_is_not_in_its_debug_output() {
        let answer = Answer {
            text: Secret::from("hunter2"),
        };
        assert!(!format!("{answer:?}").contains("hunter2"));
    }
}
