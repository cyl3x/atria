//! What the `Polkit` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`PolkitState`] onto them, and the actions and the activity a
//! config uses.

use atria_core::Secret;
use atria_core::definition::{Action, Activity, Project, Shape, View, failure_reason};

use crate::{Phase, PolkitState, PromptKind};

/// Where the request being answered stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub enum PolkitPhase {
    /// The helper is starting, or PAM hasn't asked yet.
    #[default]
    Starting,
    /// PAM asks `prompt`; `answer` answers it.
    Prompt,
    /// An answer was sent and PAM checks it, which takes seconds after a refusal.
    Checking,
    /// The helper ended without a verdict on an answer, for instance for a locked account:
    /// the last of `notices` says what it reported. Only `cancel` or another identity ends the
    /// request.
    Failed,
}

/// Why an answer failed: what `Polkit.answer-attempt` says when it has failed.
#[failure_reason(
    failed = "It didn't work, and the service doesn't say why.",
    unavailable = "The service isn't running, or went away while the answer was checked.",
    not_found = "The request isn't the one being answered: polkitd replaced or ended it, or it was cancelled.",
    not_allowed = "The request takes no answer now: PAM hasn't asked, or an answer is being checked.",
    invalid = "The answer isn't one PAM can take: it has a line break, or is longer than 510 bytes."
)]
pub enum PolkitFailureReason {
    /// PAM refused the answer. The helper asks again, and `failures` counts it.
    WrongSecret,
    /// The helper ended without a verdict (a locked account, or a helper that broke): only
    /// `cancel` or another identity ends the request. `detail` is what it reported.
    Ended,
}

/// Something PAM said during the request that needs no answer.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct PolkitNotice {
    /// Whether it reports a problem rather than what to do next.
    pub error: bool,
    /// The message, such as `Place your finger on the reader`.
    pub text: String,
}

/// A user who may authenticate the request.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct PolkitIdentity {
    /// The login name `select-identity` takes.
    pub id: String,
    /// The name to show: the account's full name, or its login name.
    pub name: String,
}

/// A fact about the request that polkit or the requesting program gave.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct PolkitDetail {
    /// The key, such as `polkit.message` or `command_line`.
    pub key: String,
    /// Its value.
    pub value: String,
}

/// A request polkit asks the user to authorize.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct PolkitRequest {
    /// Counts up with every request, as text. `answer`, `select-identity` and `cancel` take
    /// it, and a call for another request does nothing: polkitd may replace the request while
    /// the user types. Clear the answer field when it changes.
    pub id: String,
    /// Where the request is.
    pub phase: PolkitPhase,
    /// What polkit asks to authorize, such as `org.freedesktop.policykit.exec`.
    pub action_id: String,
    /// The text polkit gives for the action, such as `Authentication is needed to run `/bin/true`
    /// as the super user`.
    pub message: String,
    /// The action's icon name, for `Icons.icon`; empty when it has none.
    pub icon_name: String,
    /// What else polkit knows about the request, sorted by key.
    pub details: Vec<PolkitDetail>,
    /// The users who may authenticate the request, in polkit's order; never empty.
    pub identities: Vec<PolkitIdentity>,
    /// The `id` of the user being authenticated: the user the shell runs as where the request
    /// allows it, else the first identity.
    pub identity_id: String,
    /// PAM's question while `prompt`, such as `Password:`; empty otherwise.
    pub prompt: String,
    /// Whether the answer to `prompt` is hidden, as a password's is.
    pub prompt_secret: bool,
    /// What PAM said during the request, oldest first: what a fingerprint reader or a security key
    /// asks for, or what went wrong. Empty again once an answer was sent, and after another
    /// identity is picked.
    pub notices: Vec<PolkitNotice>,
    /// How many answers PAM refused since this identity was chosen; 0 again after another
    /// identity is picked or the session was locked. The helper asks again after each refusal.
    /// The wrong-password notice is the config's: polkit's helper sends no message for a
    /// refusal, as GNOME's and `pkttyagent`'s agents write their own. Show one, translated,
    /// while `failures` is above 0 and `phase` isn't `checking`; `answer-attempt` of this request
    /// is `failed` as `wrong-secret` meanwhile.
    pub failures: u32,
}

/// The session's Polkit authentication agent: polkit asks to authorize an action, the user
/// answers PAM's questions here, and polkit's own helper checks the answers. The shell is the
/// session's agent only while a `Logic` window places `PolkitAgent {}`; without one another agent
/// (polkit-gnome) may serve the session. Requests are answered one at a time; show the dialog
/// while `Polkit.has-request`, which reads the request from `Polkit.request`.
///
/// `request` is meaningful while `has-request`. The helper that asks PAM starts once a window
/// that shows the global has presented a frame on an output, so `request.phase` is `starting`
/// while the dialog is out of sight, an output that is off included; a dialog needs nothing for
/// it. A request that no window shows within five seconds is cancelled. Show the request's
/// `details` (the program and command line of a `pkexec`) next to the `message`, since the user
/// decides on them.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Polkit",
    availability,
    available_doc = "Whether the service runs and a helper can be reached. While it isn't, `has-request` stays false and the actions do nothing. Its `availability` is `not-running` without a polkit helper or polkitd, and `in-use` while another agent is registered for the session, such as polkit-gnome."
)]
pub struct PolkitView {
    /// The request being answered; meaningful while `has-request`.
    #[view(
        activity = PolkitAgent,
        has_doc = "Whether polkit asks something: show the dialog."
    )]
    pub request: Option<PolkitRequest>,
    /// How many more requests wait behind this one.
    pub queued: u32,
}

/// Makes the shell the session's authentication agent while it exists: polkit's requests show in
/// `Polkit.request`, answered by `answer`, `select-identity` and `cancel`. Place it in a `Logic`
/// window, with the dialog that shows them.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct PolkitAgent;

/// Answers `prompt` of the request `request-id` names. Its attempt (`answer-attempt(request-id)`)
/// is `busy` while PAM checks, then `done` once PAM accepted, or `failed`: `wrong-secret` for a
/// refusal, `ended` where the helper gave up, `not-found` for another request than the one being
/// answered, `not-allowed` unless its `phase` is `prompt`, `invalid` for an answer with a line
/// break or over 510 bytes. The text isn't kept, logged, or put in any state: clear the field that
/// held it.
#[derive(Debug, Action)]
#[action(command, no_wait, target = request_id, attempt)]
pub struct Answer {
    /// The `request.id` the answer was typed for.
    pub request_id: String,
    /// The answer to PAM's question.
    pub text: Secret,
}

/// Authenticates the request `request-id` names as another of the `identities`, starting over;
/// does nothing for a user that isn't one, or for another request.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct SelectIdentity {
    /// The `request.id` the choice was made for.
    pub request_id: String,
    /// The `id` of the identity.
    pub identity_id: String,
}

/// Cancels the request `request-id` names, if it is the one being answered: polkit learns that
/// the user refused.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct Cancel {
    /// The `request.id` the user cancelled.
    pub request_id: String,
}

/// The number a `request-id` names; 0, which no request has, for text that isn't one.
pub(crate) fn request_number(request_id: &str) -> u64 {
    request_id.parse().unwrap_or(0)
}

impl Project<PolkitState> for PolkitView {
    fn project(state: &PolkitState, (): &()) -> Self {
        Self {
            request: state.request.as_ref().map(request_view),
            queued: state.queued,
        }
    }
}

fn request_view(request: &crate::Request) -> PolkitRequest {
    let (phase, prompt) = match &request.phase {
        Phase::Starting => (PolkitPhase::Starting, None),
        Phase::Prompt(prompt) => (PolkitPhase::Prompt, Some(prompt)),
        Phase::Checking => (PolkitPhase::Checking, None),
        Phase::Failed => (PolkitPhase::Failed, None),
    };
    PolkitRequest {
        id: request.id.to_string(),
        phase,
        action_id: request.action_id.clone(),
        message: request.message.clone(),
        icon_name: request.icon.clone(),
        details: request
            .details
            .iter()
            .map(|detail| PolkitDetail {
                key: detail.key.clone(),
                value: detail.value.clone(),
            })
            .collect(),
        identities: request
            .identities
            .iter()
            .map(|identity| PolkitIdentity {
                id: identity.name.0.clone(),
                name: identity.label.clone(),
            })
            .collect(),
        identity_id: request.identity.0.clone(),
        prompt: prompt.map_or_else(String::new, |prompt| prompt.text.clone()),
        prompt_secret: prompt.is_some_and(|prompt| prompt.kind == PromptKind::Secret),
        notices: request
            .notices
            .iter()
            .map(|notice| PolkitNotice {
                error: notice.error,
                text: notice.text.clone(),
            })
            .collect(),
        failures: request.failures,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::definition::{Service as _, check_generated};

    use crate::{Detail, Identity, Notice, Polkit, Prompt, Request, UserName};

    use super::*;

    fn request(phase: Phase) -> PolkitState {
        PolkitState {
            request: Some(Request {
                id: 7,
                action_id: "org.freedesktop.policykit.exec".into(),
                message: "Authentication is needed".into(),
                icon: "dialog-password".into(),
                details: vec![Detail {
                    key: "program".into(),
                    value: "/bin/true".into(),
                }],
                identities: vec![
                    Identity {
                        name: UserName("alice".into()),
                        label: "Alice".into(),
                    },
                    Identity {
                        name: UserName("root".into()),
                        label: "root".into(),
                    },
                ],
                identity: UserName("alice".into()),
                phase,
                notices: vec![Notice {
                    error: false,
                    text: "Place your finger".into(),
                }],
                error: "Authentication failure".into(),
                failures: 2,
            }),
            queued: 1,
        }
    }

    fn prompt(kind: PromptKind, text: &str) -> Phase {
        Phase::Prompt(Prompt {
            kind,
            text: text.into(),
        })
    }

    fn shown(state: &PolkitState) -> PolkitRequest {
        PolkitView::project(state, &())
            .request
            .expect("a request is shown")
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Polkit::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_request_is_shown_with_its_facts_and_identities() {
        let view = PolkitView::project(&request(Phase::Starting), &());
        assert_eq!(view.queued, 1);
        let request = view.request.expect("a request is shown");
        assert_eq!(request.phase, PolkitPhase::Starting);
        assert_eq!(request.id, "7");
        assert_eq!(request.action_id, "org.freedesktop.policykit.exec");
        assert_eq!(request.message, "Authentication is needed");
        assert_eq!(request.icon_name, "dialog-password");
        assert_eq!(
            request.details,
            vec![PolkitDetail {
                key: "program".into(),
                value: "/bin/true".into(),
            }]
        );
        assert_eq!(
            request.identities,
            vec![
                PolkitIdentity {
                    id: "alice".into(),
                    name: "Alice".into(),
                },
                PolkitIdentity {
                    id: "root".into(),
                    name: "root".into(),
                },
            ]
        );
        assert_eq!(request.identity_id, "alice");
        assert_eq!(
            request.notices,
            [PolkitNotice {
                error: false,
                text: "Place your finger".into(),
            }]
        );
        assert_eq!(request.failures, 2);
        assert_eq!(request.prompt, "");
        assert!(!request.prompt_secret);
    }

    #[test]
    fn the_prompt_shows_only_in_its_phase_and_says_whether_it_hides_the_answer() {
        let hidden = shown(&request(prompt(PromptKind::Secret, "Password:")));
        assert_eq!(hidden.phase, PolkitPhase::Prompt);
        assert_eq!(hidden.prompt, "Password:");
        assert!(hidden.prompt_secret);

        let visible = shown(&request(prompt(PromptKind::Visible, "Code:")));
        assert_eq!(visible.prompt, "Code:");
        assert!(!visible.prompt_secret);

        assert_eq!(
            shown(&request(Phase::Checking)).phase,
            PolkitPhase::Checking
        );
        assert_eq!(shown(&request(Phase::Failed)).phase, PolkitPhase::Failed);
    }

    #[test]
    fn an_action_without_an_icon_has_none() {
        let mut state = request(Phase::Starting);
        if let Some(request) = &mut state.request {
            request.icon.clear();
        }
        assert_eq!(shown(&state).icon_name, "");
    }

    #[test]
    fn nothing_shows_without_a_request_but_the_queue() {
        let idle = PolkitState {
            request: None,
            queued: 2,
        };
        assert_eq!(
            PolkitView::project(&idle, &()),
            PolkitView {
                request: None,
                queued: 2,
            }
        );
    }

    #[test]
    fn an_unchanged_request_is_an_equal_view() {
        let state = request(prompt(PromptKind::Secret, "Password:"));
        assert_eq!(
            PolkitView::project(&state, &()),
            PolkitView::project(&state.clone(), &())
        );
        let mut changed = state.clone();
        if let Some(request) = &mut changed.request {
            request.failures += 1;
        }
        assert_ne!(
            PolkitView::project(&state, &()),
            PolkitView::project(&changed, &())
        );
    }

    #[test]
    fn a_request_id_that_is_no_number_names_no_request() {
        assert_eq!(request_number("7"), 7);
        for text in ["", "x", "-1", "7 "] {
            assert_eq!(request_number(text), 0, "{text:?}");
        }
    }

    #[test]
    fn an_action_with_a_password_is_not_in_its_debug_output() {
        let action = Answer {
            request_id: "1".into(),
            text: Secret::from("hunter2"),
        };
        assert!(!format!("{action:?}").contains("hunter2"));
    }
}
