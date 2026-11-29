//! What the `Pinentry` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`PinentryState`] onto them, and the actions and the activity a
//! config uses.

use atria_core::Secret;
use atria_core::actor::Failure;
use atria_core::definition::{Action, Activity, Project, Shape, View, failure_reason};

use crate::{Mode, PinentryState};

/// What the request asks of the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub enum PinentryMode {
    /// A passphrase or PIN: a hidden field, answered with `answer`.
    #[default]
    Pin,
    /// A question: `confirm(true)` for OK, `confirm(false)` for the third button where
    /// `has-not-ok-label`, `cancel` for the cancel button.
    Confirm,
    /// A message with one button: `confirm(true)` closes it.
    Message,
}

/// Why an answer failed: what `Pinentry.answer-attempt` says when it has failed.
#[failure_reason(
    failed = "It didn't work, and the service doesn't say why: the pinentry program left before the answer reached it.",
    unavailable = "The service isn't running, or stopped listening while the answer was under way.",
    not_found = "The request isn't the one being asked: gpg-agent replaced or ended it.",
    invalid = "The answer doesn't fit the request: it isn't a `pin` request."
)]
pub enum PinentryFailureReason {
    /// gpg-agent refused the answer, such as a wrong passphrase: it asks again as a new request
    /// (a new `request.id`) whose `error` has the same words. `detail` is what gpg-agent said, such
    /// as `Bad Passphrase (try 2 of 3)`.
    WrongSecret,
    /// The two fields of a new passphrase differed: the request stays. `detail` is what
    /// gpg-agent gave for it, or a line of English where it gave none.
    Mismatch,
}

/// A question gpg-agent asks the user.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct PinentryRequest {
    /// Counts up with every request, as text: clear the fields when it changes, since gpg asks
    /// again after a wrong passphrase.
    pub id: String,
    /// What the request asks of the user.
    pub mode: PinentryMode,
    /// The window's title, such as `Unlock the key`; empty where gpg gave none.
    pub title: String,
    /// What the request is about, such as the key being unlocked, possibly several lines.
    pub description: String,
    /// What gpg-agent said for this prompt, such as `Bad Passphrase (try 2 of 3)` where it asks
    /// again after a refusal; empty for none. It can come with a request nobody answered.
    pub error: String,
    /// The label of the passphrase field, such as `Passphrase:`, in the user's language where
    /// gpg-agent translates it; empty where gpg gave none.
    pub prompt: String,
    /// The OK button's label, in the user's language where gpg-agent translates it; empty where
    /// gpg gave none: use your own wording.
    pub ok_label: String,
    /// The cancel button's label, in the user's language where gpg-agent translates it; empty
    /// where gpg gave none.
    pub cancel_label: String,
    /// The process that asked gpg-agent, such as `gpg` or `git`, as gpg-agent names it; meaningful
    /// while `has-requested-by`. It is gpg-agent's word, read by the shell from `/proc`: a hint to
    /// show, never a check.
    #[shape(
        has_doc = "Whether the request came with gpg-agent's `owner`. A request without it didn't come through gpg-agent: say so in the dialog, since anything of the user's can ask."
    )]
    pub requested_by: Option<String>,
    /// Whether the request has a cancel button: false for a `message`.
    pub cancel_offered: bool,
    /// The third button's label while `has-not-ok-label`.
    #[shape(
        has_doc = "Whether the request has a third button, a `confirm` that can be declined as well as cancelled."
    )]
    pub not_ok_label: Option<String>,
    /// The label of the second field while `has-repeat-prompt`.
    #[shape(
        has_doc = "Whether the request is for a new passphrase, typed twice: `answer` takes both."
    )]
    pub repeat_prompt: Option<String>,
    /// The bar's label while `has-quality-bar`, such as `Quality:`.
    #[shape(
        has_doc = "Whether the request has a passphrase strength bar: `check-quality` fills `quality`."
    )]
    pub quality_bar: Option<String>,
    /// How good the passphrase is, 0 to 1, while `has-quality`.
    #[shape(has_doc = "Whether gpg has scored the passphrase typed so far.")]
    pub quality: Option<f64>,
    /// Whether gpg scored the passphrase as poor; `quality` is then how poor.
    pub quality_poor: bool,
    /// When the request gives up, as seconds since the Unix epoch (`Clock.now`'s unit), while
    /// `has-timeout-end`.
    #[shape(has_doc = "Whether the request gives up by itself.")]
    pub timeout_end: Option<f64>,
    /// Whether the dialog may offer to save the passphrase in the password manager: a `pin`
    /// request that isn't for a new passphrase, which gpg-agent allows an external cache for,
    /// with a Secret Service present. Pass the choice to `answer`'s `store`.
    pub store_offered: bool,
}

/// GnuPG's pinentry: gpg-agent asks for a passphrase or PIN, or a confirmation, and the user
/// answers here instead of in a window of another program. The shell listens for the pinentry
/// program only while a `Logic` window places `PinentryAgent {}`; without one, gpg-agent's
/// pinentry program runs its fallback or refuses. Set gpg-agent's `pinentry-program` to
/// `pinentry-atria`, the small program that forwards its questions to the shell. Show the dialog
/// while `Pinentry.has-request`, which reads the question from `Pinentry.request`.
///
/// `request` is meaningful while `has-request`.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Pinentry",
    availability,
    available_doc = "Whether the service runs. While it isn't, `has-request` stays false and the actions do nothing."
)]
pub struct PinentryView {
    /// The question being asked; meaningful while `has-request`.
    #[view(
        activity = PinentryAgent,
        has_doc = "Whether a request is being asked: show the dialog."
    )]
    pub request: Option<PinentryRequest>,
    /// How many more requests wait behind this one.
    pub queued: u32,
}

/// Makes the shell listen for gpg-agent's pinentry program while it exists: requests show in
/// `Pinentry.request`, answered by `answer`, `confirm`, `check-quality`, `stop-timeout` and
/// `cancel`. Place it in a `Logic` window, with the dialog that shows them.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct PinentryAgent;

/// Answers a `pin` request with the passphrase, and `repeated` with what the second field holds
/// (ignored without `has-repeat-prompt`; when they differ the request stays). The text isn't kept,
/// logged, or put in any state: clear the fields that held it. Each action names the request it
/// is for (`request-id`, the `id` of `request`) and does nothing for another: gpg asks again after
/// a wrong passphrase, and a request can be replaced while the user types.
///
/// Its attempt (`answer-attempt(request-id)`) is `busy` once the answer went to gpg-agent, until
/// gpg-agent has checked it: `done` when it took the passphrase, `failed` as `wrong-secret` when it asks
/// again (`detail` is its words, which the new request carries as `error` too), as `mismatch` for
/// two different fields, as `not-found` for another request than the one asked, as `invalid` for
/// a request that wants no passphrase. The answered request stays as `request` while it is busy,
/// until gpg-agent's next command, and takes no more actions.
#[derive(Debug, Action)]
#[action(command, no_wait, target = request_id, attempt)]
pub struct Answer {
    /// The `request.id` the answer was typed for.
    pub request_id: String,
    /// The passphrase.
    pub secret: Secret,
    /// What the second field holds.
    pub repeated: Secret,
    /// Whether to save the passphrase in the password manager, after it went back to gpg. Ignored
    /// unless the request has `store-offered`.
    pub store: bool,
}

/// Answers a `confirm` or `message` request: `true` is OK, `false` the third button.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct Confirm {
    /// The `request.id` the choice was made for.
    pub request_id: String,
    /// Whether OK was chosen.
    pub ok: bool,
}

/// Asks gpg how good the passphrase typed so far is; the answer arrives as `quality`. Does nothing
/// without `has-quality-bar`. Call it when the field changes: the check goes out 300 ms after the
/// last call, so a key per call sends one check.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct CheckQuality {
    /// The `request.id` the passphrase is typed for.
    pub request_id: String,
    /// The passphrase typed so far.
    pub secret: Secret,
}

/// Stops the request's timeout, as when the user has started to answer; `has-timeout-end` turns
/// false. Does nothing for a request without a timeout or one that ended.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct StopTimeout {
    /// The `request.id` whose timeout stops.
    pub request_id: String,
}

/// Cancels the request: gpg learns that the user did.
#[derive(Debug, Action)]
#[action(command, no_wait)]
pub struct Cancel {
    /// The `request.id` the user cancelled.
    pub request_id: String,
}

/// Why gpg-agent refused an answer: what it said when it asked again.
pub(crate) fn refused(said: &str) -> Failure<PinentryFailureReason> {
    Failure::new(PinentryFailureReason::WrongSecret, said)
}

/// Why a new passphrase wasn't sent: gpg-agent's text for it, or English where it gave none.
pub(crate) fn mismatch(said: &str) -> Failure<PinentryFailureReason> {
    let detail = if said.is_empty() {
        "the two passphrases differ"
    } else {
        said
    };
    Failure::new(PinentryFailureReason::Mismatch, detail)
}

/// The number a `request-id` names; 0, which no request has, for text that isn't one.
pub(crate) fn request_number(request_id: &str) -> u64 {
    request_id.parse().unwrap_or(0)
}

impl Project<PinentryState> for PinentryView {
    fn project(state: &PinentryState, (): &()) -> Self {
        Self {
            request: state.request.as_ref().map(request_view),
            queued: state.queued,
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "seconds since the epoch are far below 2^53"
)]
fn seconds(seconds: u64) -> f64 {
    seconds as f64
}

fn request_view(request: &crate::Request) -> PinentryRequest {
    let ask = &request.ask;
    PinentryRequest {
        id: request.id.to_string(),
        mode: match ask.mode() {
            Mode::Pin => PinentryMode::Pin,
            Mode::Confirm => PinentryMode::Confirm,
            Mode::Message => PinentryMode::Message,
        },
        title: ask.title.clone(),
        description: ask.description.clone(),
        prompt: ask.prompt.clone(),
        error: ask.error.clone(),
        ok_label: ask.ok.clone(),
        cancel_label: ask.cancel.clone(),
        requested_by: request.requested_by.clone(),
        cancel_offered: request.mode() != Mode::Message,
        not_ok_label: ask.not_ok.clone(),
        repeat_prompt: ask.repeat.clone(),
        quality_bar: ask.quality_bar.clone(),
        quality: request
            .quality
            .map(|score| f64::from(score.unsigned_abs().min(100)) / 100.0),
        quality_poor: request.quality.is_some_and(|score| score < 0),
        timeout_end: request.ends_at.map(seconds),
        store_offered: request.store_offered,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::definition::{Service as _, Value, check_generated};
    use atria_test_support::Properties;

    use crate::{Ask, Pinentry, Request};

    use super::*;

    fn state(mode: Mode) -> PinentryState {
        PinentryState {
            request: Some(Request {
                id: 3,
                ask: Ask {
                    mode: Some(mode),
                    title: "Unlock".into(),
                    description: "Enter the passphrase".into(),
                    prompt: "Passphrase:".into(),
                    error: "Bad Passphrase".into(),
                    ok: "_OK".into(),
                    cancel: "_Cancel".into(),
                    not_ok: Some("_No".into()),
                    repeat: Some("Repeat:".into()),
                    repeat_error: "differ".into(),
                    quality_bar: Some("Quality:".into()),
                    timeout: 30,
                    owner: Some(4321),
                    cache_key: None,
                },
                quality: Some(-40),
                ends_at: Some(1_900_000_000),
                requested_by: Some("gpg".into()),
                store_offered: true,
            }),
            queued: 1,
        }
    }

    fn shown(state: &PinentryState) -> PinentryRequest {
        PinentryView::project(state, &())
            .request
            .expect("a request is shown")
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Pinentry::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_request_is_shown_with_its_texts_and_options() {
        let view = PinentryView::project(&state(Mode::Confirm), &());
        assert_eq!(view.queued, 1);
        let request = view.request.expect("a request is shown");
        assert_eq!(request.id, "3");
        assert_eq!(request.mode, PinentryMode::Confirm);
        assert_eq!(request.title, "Unlock");
        assert_eq!(request.cancel_label, "_Cancel");
        assert!(request.cancel_offered);
        assert_eq!(request.not_ok_label.as_deref(), Some("_No"));
        assert_eq!(request.repeat_prompt.as_deref(), Some("Repeat:"));
        assert_eq!(request.quality_bar.as_deref(), Some("Quality:"));
        assert_eq!(request.timeout_end, Some(1_900_000_000.0));
        assert_eq!(request.requested_by.as_deref(), Some("gpg"));
    }

    #[test]
    fn a_request_without_an_owner_has_no_requester() {
        let mut state = state(Mode::Pin);
        if let Some(request) = &mut state.request {
            request.requested_by = None;
        }
        assert_eq!(shown(&state).requested_by, None);
    }

    #[test]
    fn a_refusal_and_a_mismatch_are_failures_of_their_own_reason() {
        let refused = refused("Bad Passphrase (try 2 of 3)");
        assert_eq!(refused.reason, PinentryFailureReason::WrongSecret);
        assert_eq!(refused.detail, "Bad Passphrase (try 2 of 3)");
        let mismatch = mismatch("differ");
        assert_eq!(mismatch.reason, PinentryFailureReason::Mismatch);
        assert_eq!(mismatch.detail, "differ");
    }

    #[test]
    fn a_mismatch_gpg_gave_no_text_for_has_a_line_of_english() {
        let mismatch = mismatch("");
        assert_eq!(mismatch.reason, PinentryFailureReason::Mismatch);
        assert_ne!(mismatch.detail, "");
    }

    #[test]
    fn the_quality_is_a_fraction_and_poor_when_negative() {
        let request = shown(&state(Mode::Pin));
        assert_eq!(request.quality, Some(0.4));
        assert!(request.quality_poor);

        let mut good = state(Mode::Pin);
        if let Some(request) = &mut good.request {
            request.quality = Some(250);
        }
        let request = shown(&good);
        assert_eq!(request.quality, Some(1.0));
        assert!(!request.quality_poor);

        if let Some(request) = &mut good.request {
            request.quality = Some(0);
        }
        assert!(!shown(&good).quality_poor, "a score of 0 isn't poor");
    }

    #[test]
    fn a_message_has_no_cancel_button() {
        assert!(!shown(&state(Mode::Message)).cancel_offered);
    }

    #[test]
    fn nothing_shows_without_a_request_but_the_queue() {
        let idle = PinentryState {
            request: None,
            queued: 2,
        };
        assert_eq!(
            PinentryView::project(&idle, &()),
            PinentryView {
                request: None,
                queued: 2,
            }
        );
    }

    #[test]
    fn an_unchanged_request_is_an_equal_view() {
        let state = state(Mode::Pin);
        assert_eq!(
            PinentryView::project(&state, &()),
            PinentryView::project(&state.clone(), &())
        );
        let mut changed = state.clone();
        if let Some(request) = &mut changed.request {
            request.quality = Some(10);
        }
        assert_ne!(
            PinentryView::project(&state, &()),
            PinentryView::project(&changed, &())
        );
    }

    #[test]
    fn the_view_writes_every_property_the_file_declares() {
        let definition = Pinentry::definition();
        let written = Properties::of(&definition.globals[0], Some(&state(Mode::Pin)));
        assert_eq!(written.get("has-request"), Some(&Value::Bool(true)));
        assert!(written.get("request").is_some());
        assert!(written.get("queued").is_some());
        assert!(written.get("wants-requests").is_none());
    }

    #[test]
    fn a_request_id_that_is_no_number_names_no_request() {
        assert_eq!(request_number("3"), 3);
        assert_eq!(request_number("x"), 0, "text that is no number");
    }

    #[test]
    fn an_action_with_a_passphrase_is_not_in_its_debug_output() {
        let answer = Answer {
            request_id: "1".into(),
            secret: Secret::from("hunter2"),
            repeated: Secret::from("hunter3"),
            store: false,
        };
        assert!(!format!("{answer:?}").contains("hunter"));
        let check = CheckQuality {
            request_id: "1".into(),
            secret: Secret::from("hunter2"),
        };
        assert!(!format!("{check:?}").contains("hunter2"));
    }
}
