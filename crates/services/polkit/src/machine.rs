//! The requests' state machine: pure, so that tests drive it with the helper's lines and the
//! user's commands and read back what the service must do. It owns no I/O: [`Effect`]s say what to
//! start, send, stop and answer.
//!
//! # Notes
//!
//! - **The state machine** (`machine.rs`, no I/O): `begin`, `cancel`, `answer`, `select`, `heard`,
//!   `cancel_all`, each returning effects (`Start`, `Stop`, `Send`, `Done`) that the service
//!   carries out in order. A helper's lines carry its generation, so a stopped helper's last words
//!   are dropped. The phases: `Starting`, `Prompt` (kind and text), `Checking`, `Failed`.
//! - **No helper unless the request was seen:** a helper starts only after the dialog was
//!   presented on an output ([`Machine::presented`]) and while the session isn't locking or
//!   locked, since polkit-1's PAM stack can hold a fingerprint or a security key that a touch
//!   approves without a password. A request that arrives under a lock waits, publishes nothing
//!   (so no dialog shows), and is published after the unlock; a lock that begins stops the
//!   helper that runs, and its request starts over after the unlock.
//! - **A cancel can come before its call:** polkitd's `CancelAuthentication` may overtake the
//!   `BeginAuthentication` it belongs to, which is still looking up accounts; the machine
//!   remembers the cookies cancelled that way, and answers their calls as cancelled.

use std::collections::VecDeque;

use crate::helper::{Cookie, Line};
use crate::state::{Detail, Identity, Notice, Phase, PolkitState, Request, Secret, UserName};

/// Requests held at once, the active one included. polkitd asks for one per blocked action; a
/// program asking in a loop must not grow the queue without end.
pub(crate) const MAX_REQUESTS: usize = 8;

/// Cookies remembered as cancelled before their call came: a cancel that outran its call, so the
/// dialog never shows for a request polkitd withdrew.
const MAX_EARLY_CANCELS: usize = MAX_REQUESTS;

/// The most notices a request keeps.
const MAX_NOTICES: usize = 16;

/// The longest answer the helper reads in one piece: it reads each with `fgets` into
/// `PAM_MAX_RESP_SIZE` (512) bytes, less the line break and the terminator, and a longer answer's
/// rest would answer the next question.
pub(crate) const MAX_ANSWER: usize = 510;

/// A `BeginAuthentication` call, as the server read it.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// The request's number, which the machine gives it in [`Machine::begin`]; 0 before.
    pub(crate) id: u64,
    pub(crate) cookie: Cookie,
    pub(crate) action_id: String,
    pub(crate) message: String,
    pub(crate) icon: String,
    pub(crate) details: Vec<Detail>,
    pub(crate) identities: Vec<Identity>,
}

/// How a call ends: what `BeginAuthentication` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The helper accepted the user, and told polkitd.
    Authenticated,
    /// polkitd, the user, or a timeout ended the request.
    Cancelled,
    /// The request couldn't be taken or carried out.
    Failed(String),
}

/// Why an answer isn't taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The request isn't the one being answered.
    NoRequest,
    /// The request has no question that waits for an answer.
    NoQuestion,
    /// The answer has a line break or is too long.
    BadAnswer,
}

/// What the service does next, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Starts a helper for `user`; its lines come back with this `generation`.
    Start {
        generation: u64,
        user: UserName,
        cookie: Cookie,
    },
    /// Ends the helper that is running, if there is one.
    Stop,
    /// Writes an answer to the helper.
    Send(Secret),
    /// Answers the call that gave `cookie`.
    Done { cookie: Cookie, outcome: Outcome },
}

/// What came from a helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Heard {
    Line(Line),
    /// It couldn't be started, ended, or didn't follow the protocol.
    Ended(String),
}

#[derive(Debug)]
struct Active {
    identity: UserName,
    generation: u64,
    phase: Phase,
    notices: Vec<Notice>,
    error: String,
    failures: u32,
    /// Whether an answer went to this helper: a refusal after one is a wrong answer, which asks
    /// again; without one it's the helper giving up, which asking again wouldn't change.
    answered: bool,
    /// Whether the helper waits for the dialog to be presented ([`Machine::presented`]): the
    /// request is published, and PAM starts once it was seen.
    waiting_for_presentation: bool,
}

impl Active {
    /// Keeps what PAM said, the oldest dropped past [`MAX_NOTICES`].
    fn say(&mut self, error: bool, text: String) {
        if self.notices.len() >= MAX_NOTICES {
            self.notices.remove(0);
        }
        self.notices.push(Notice { error, text });
    }
}

/// The requests: the first is active, the rest wait.
#[derive(Debug)]
pub(crate) struct Machine {
    queue: VecDeque<Entry>,
    active: Option<Active>,
    /// Cookies polkitd cancelled that no request had yet, oldest first.
    early_cancels: VecDeque<Cookie>,
    /// The session is locking or locked: no window shows a dialog.
    locked: bool,
    generation: u64,
    /// The number of the last request that began.
    last_id: u64,
    /// The user the shell runs as, who is chosen first where the request allows it.
    preferred: Option<UserName>,
}

impl Machine {
    pub(crate) fn new(preferred: Option<UserName>, locked: bool) -> Self {
        Self {
            queue: VecDeque::new(),
            active: None,
            early_cancels: VecDeque::new(),
            locked,
            generation: 0,
            last_id: 0,
            preferred,
        }
    }

    /// The machine of a later run: its requests are numbered after the `last_id` earlier ones
    /// had, so a command for a request of the run before names none of this one's.
    pub(crate) fn numbered_after(mut self, last_id: u64) -> Self {
        self.last_id = last_id;
        self
    }

    /// The number of the last request that began.
    pub(crate) fn last_id(&self) -> u64 {
        self.last_id
    }

    /// The state to publish.
    pub(crate) fn state(&self) -> PolkitState {
        let (Some(entry), Some(active)) = (self.queue.front(), &self.active) else {
            return PolkitState::default();
        };
        PolkitState {
            request: Some(Request {
                id: entry.id,
                action_id: entry.action_id.clone(),
                message: entry.message.clone(),
                icon: entry.icon.clone(),
                details: entry.details.clone(),
                identities: entry.identities.clone(),
                identity: active.identity.clone(),
                phase: active.phase.clone(),
                notices: active.notices.clone(),
                error: active.error.clone(),
                failures: active.failures,
            }),
            queued: u32::try_from(self.queue.len().saturating_sub(1)).unwrap_or(u32::MAX),
        }
    }

    /// Whether a helper may run: the session isn't locking or locked.
    fn may_start(&self) -> bool {
        !self.locked
    }

    /// The session starts locking or is unlocked. A lock stops the helper, whose request starts
    /// over after the unlock.
    pub(crate) fn locked(&mut self, locked: bool) -> Vec<Effect> {
        self.locked = locked;
        if locked && self.active.take().is_some() {
            return vec![Effect::Stop];
        }
        self.resume()
    }

    fn resume(&mut self) -> Vec<Effect> {
        if self.active.is_some() || !self.may_start() {
            return Vec::new();
        }
        self.start_front()
    }

    /// A new request. Refused (and answered `Failed`) when its cookie is in use already, it has no
    /// one to authenticate it, or too many wait.
    pub(crate) fn begin(&mut self, mut entry: Entry) -> Vec<Effect> {
        if let Some(index) = self
            .early_cancels
            .iter()
            .position(|cookie| *cookie == entry.cookie)
        {
            self.early_cancels.remove(index);
            return vec![Effect::Done {
                cookie: entry.cookie,
                outcome: Outcome::Cancelled,
            }];
        }
        let refusal = if self
            .queue
            .iter()
            .any(|queued| queued.cookie == entry.cookie)
        {
            Some("a request with this cookie is under way")
        } else if entry.identities.is_empty() {
            Some("no user can authenticate this request")
        } else if self.queue.len() >= MAX_REQUESTS {
            Some("too many requests are waiting")
        } else {
            None
        };
        if let Some(reason) = refusal {
            return vec![Effect::Done {
                cookie: entry.cookie,
                outcome: Outcome::Failed(reason.to_owned()),
            }];
        }
        self.last_id = self.last_id.wrapping_add(1);
        entry.id = self.last_id;
        self.queue.push_back(entry);
        if self.active.is_some() {
            return Vec::new();
        }
        self.start_front()
    }

    /// polkitd cancels the request with `cookie`; one that isn't here yet is cancelled when it
    /// comes.
    pub(crate) fn cancel(&mut self, cookie: &Cookie) -> Vec<Effect> {
        let Some(index) = self.queue.iter().position(|entry| &entry.cookie == cookie) else {
            if self.early_cancels.len() >= MAX_EARLY_CANCELS {
                self.early_cancels.pop_front();
            }
            self.early_cancels.push_back(cookie.clone());
            return Vec::new();
        };
        if index == 0 {
            return self.finish(Outcome::Cancelled);
        }
        self.queue.remove(index).map_or_else(Vec::new, |entry| {
            vec![Effect::Done {
                cookie: entry.cookie,
                outcome: Outcome::Cancelled,
            }]
        })
    }

    /// The user cancels request `id`, which is dropped unless it is the active one: the dialog
    /// may still show a request that polkitd has replaced.
    pub(crate) fn cancel_active(&mut self, id: u64) -> Vec<Effect> {
        if self.active.is_none() || !self.is_front(id) {
            return Vec::new();
        }
        self.finish(Outcome::Cancelled)
    }

    /// Ends every request: nobody shows them, or polkitd is gone.
    pub(crate) fn cancel_all(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.active.take().is_some() {
            effects.push(Effect::Stop);
        }
        effects.extend(self.queue.drain(..).map(|entry| Effect::Done {
            cookie: entry.cookie,
            outcome: Outcome::Cancelled,
        }));
        effects
    }

    /// Whether request `id` is the one being answered.
    fn is_front(&self, id: u64) -> bool {
        self.queue.front().is_some_and(|entry| entry.id == id)
    }

    /// The user's answer to request `id`. Taken only while that request is the active one and a
    /// question waits, on one line, and at most [`MAX_ANSWER`] bytes: an answer typed for a
    /// request that polkitd has replaced meanwhile must not reach the next one.
    pub(crate) fn answer(&mut self, id: u64, secret: Secret) -> Vec<Effect> {
        if self.refusal(id, &secret).is_some() {
            return Vec::new();
        }
        let Some(active) = &mut self.active else {
            return Vec::new();
        };
        active.phase = Phase::Checking;
        active.answered = true;
        active.notices.clear();
        active.error.clear();
        vec![Effect::Send(secret)]
    }

    /// Why [`answer`](Self::answer) would drop `secret` for request `id`, if it would.
    pub(crate) fn refusal(&self, id: u64, secret: &Secret) -> Option<Refusal> {
        let Some(active) = &self.active else {
            return Some(Refusal::NoRequest);
        };
        if !self.is_front(id) {
            Some(Refusal::NoRequest)
        } else if !matches!(active.phase, Phase::Prompt(_)) {
            Some(Refusal::NoQuestion)
        } else if secret.expose().contains(['\n', '\r']) || secret.expose().len() > MAX_ANSWER {
            Some(Refusal::BadAnswer)
        } else {
            None
        }
    }

    /// The cookie of the request being answered, to match its end.
    pub(crate) fn front_cookie(&self) -> Option<Cookie> {
        self.queue.front().map(|entry| entry.cookie.clone())
    }

    /// The user picks another identity of request `id`, which starts over with it; dropped unless
    /// `id` is the active request.
    pub(crate) fn select(&mut self, id: u64, user: &UserName) -> Vec<Effect> {
        let allowed = self.queue.front().is_some_and(|entry| {
            entry.id == id
                && entry
                    .identities
                    .iter()
                    .any(|identity| &identity.name == user)
        });
        let Some(active) = &self.active else {
            return Vec::new();
        };
        if !allowed || &active.identity == user {
            return Vec::new();
        }
        let mut effects = vec![Effect::Stop];
        effects.extend(self.start_helper(user.clone(), 0, Wait::No));
        // what PAM said to the other user says nothing about this one
        if let Some(active) = &mut self.active {
            active.notices.clear();
            active.error.clear();
        }
        effects
    }

    /// What the helper of `generation` said; what an older helper said is dropped.
    pub(crate) fn heard(&mut self, generation: u64, heard: Heard) -> Vec<Effect> {
        let Some(active) = &mut self.active else {
            return Vec::new();
        };
        if active.generation != generation {
            return Vec::new();
        }
        match heard {
            Heard::Line(Line::Prompt(prompt)) => active.phase = Phase::Prompt(prompt),
            Heard::Line(Line::Info(text)) => active.say(false, text),
            Heard::Line(Line::Error(text)) => {
                active.error.clone_from(&text);
                active.say(true, text);
            }
            Heard::Line(Line::Success) => return self.finish(Outcome::Authenticated),
            Heard::Line(Line::Failure) if active.answered => {
                let (user, failures) = (active.identity.clone(), active.failures.saturating_add(1));
                let mut effects = vec![Effect::Stop];
                effects.extend(self.start_helper(user, failures, Wait::No));
                return effects;
            }
            Heard::Line(Line::Failure) => {
                active.phase = Phase::Failed;
                if active.error.is_empty() {
                    "authentication failed".clone_into(&mut active.error);
                    active.say(true, "authentication failed".to_owned());
                }
                return vec![Effect::Stop];
            }
            Heard::Ended(reason) => {
                active.phase = Phase::Failed;
                active.error.clone_from(&reason);
                active.say(true, reason);
                return vec![Effect::Stop];
            }
        }
        Vec::new()
    }

    /// Ends the active request and moves on to the next.
    fn finish(&mut self, outcome: Outcome) -> Vec<Effect> {
        self.active = None;
        let mut effects = vec![Effect::Stop];
        if let Some(entry) = self.queue.pop_front() {
            effects.push(Effect::Done {
                cookie: entry.cookie,
                outcome,
            });
        }
        effects.extend(self.start_front());
        effects
    }

    fn start_front(&mut self) -> Vec<Effect> {
        if !self.may_start() {
            return Vec::new();
        }
        let Some(entry) = self.queue.front() else {
            return Vec::new();
        };
        let user = self
            .preferred
            .as_ref()
            .filter(|preferred| entry.identities.iter().any(|id| &id.name == *preferred))
            .or_else(|| entry.identities.first().map(|id| &id.name))
            .cloned();
        user.map_or_else(Vec::new, |user| {
            self.start_helper(user, 0, Wait::ForPresentation)
        })
    }

    /// The request whose helper waits for its dialog to be presented, if one does.
    pub(crate) fn awaiting_presentation(&self) -> Option<u64> {
        let front = self.queue.front()?;
        self.active
            .as_ref()
            .filter(|active| active.waiting_for_presentation)
            .map(|_| front.id)
    }

    /// The windows that show request `id` have presented a frame on an output: the helper starts.
    /// Dropped for any other request and when no helper waits, as after a lock began.
    pub(crate) fn presented(&mut self, id: u64) -> Vec<Effect> {
        if self.awaiting_presentation() != Some(id) {
            return Vec::new();
        }
        let (Some(entry), Some(active)) = (self.queue.front(), &mut self.active) else {
            return Vec::new();
        };
        active.waiting_for_presentation = false;
        vec![Effect::Start {
            generation: active.generation,
            user: active.identity.clone(),
            cookie: entry.cookie.clone(),
        }]
    }

    /// Starts a helper for the front request as `user`, with the PAM state of a new attempt: at
    /// once, or after the request was presented ([`Wait::ForPresentation`]), which publishes it
    /// first.
    fn start_helper(&mut self, user: UserName, failures: u32, wait: Wait) -> Vec<Effect> {
        let Some(entry) = self.queue.front() else {
            return Vec::new();
        };
        let (notices, error) = self
            .active
            .take()
            .map(|active| (active.notices, active.error))
            .unwrap_or_default();
        self.generation = self.generation.wrapping_add(1);
        let effect = Effect::Start {
            generation: self.generation,
            user: user.clone(),
            cookie: entry.cookie.clone(),
        };
        self.active = Some(Active {
            identity: user,
            generation: self.generation,
            phase: Phase::Starting,
            // after a refusal, what PAM said about it stays until the next answer
            notices,
            error,
            failures,
            answered: false,
            waiting_for_presentation: wait == Wait::ForPresentation,
        });
        match wait {
            Wait::No => vec![effect],
            Wait::ForPresentation => Vec::new(),
        }
    }
}

/// When a helper starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// At once: the dialog was presented already.
    No,
    /// When the dialog was presented: the first helper of a request.
    ForPresentation,
}

#[cfg(test)]
mod tests {
    use crate::state::{Prompt, PromptKind};
    use std::assert_matches;

    use super::*;

    fn cookie(text: &str) -> Cookie {
        Cookie(text.to_owned())
    }

    fn user(name: &str) -> UserName {
        UserName(name.to_owned())
    }

    fn entry(cookie_text: &str, users: &[&str]) -> Entry {
        Entry {
            id: 0,
            cookie: cookie(cookie_text),
            action_id: "org.example.act".into(),
            message: "Authentication is needed".into(),
            icon: String::new(),
            details: Vec::new(),
            identities: users
                .iter()
                .map(|name| Identity {
                    name: user(name),
                    label: (*name).to_owned(),
                })
                .collect(),
        }
    }

    fn password_prompt() -> Heard {
        Heard::Line(Line::Prompt(Prompt {
            kind: PromptKind::Secret,
            text: "Password:".into(),
        }))
    }

    /// Reports the request the machine waits to start as presented, as the runtime does once its
    /// dialog was seen; what that starts.
    fn presented(machine: &mut Machine) -> Vec<Effect> {
        let waiting = machine
            .awaiting_presentation()
            .expect("a helper waits for the presentation");
        machine.presented(waiting)
    }

    /// A machine with `alice` running it, and one request for `root` and `alice` already asking
    /// its password through the helper of generation 1.
    fn asking() -> Machine {
        let mut machine = Machine::new(Some(user("alice")), false);
        assert_eq!(machine.begin(entry("c1", &["root", "alice"])), []);
        let started = presented(&mut machine);
        assert_eq!(
            started,
            [Effect::Start {
                generation: 1,
                user: user("alice"),
                cookie: cookie("c1")
            }],
            "the shell's own user is chosen first"
        );
        assert_eq!(machine.heard(1, password_prompt()), []);
        machine
    }

    fn phase(machine: &Machine) -> Phase {
        machine.state().request.unwrap().phase
    }

    #[test]
    fn nothing_is_asked_until_a_request_comes() {
        let machine = Machine::new(None, false);
        assert_eq!(machine.state(), PolkitState::default());
    }

    #[test]
    fn a_request_starts_with_the_first_identity_when_the_shells_user_isnt_one() {
        let mut machine = Machine::new(Some(user("alice")), false);
        machine.begin(entry("c1", &["root", "bob"]));
        let effects = presented(&mut machine);
        assert_matches!(&effects[..], [Effect::Start { user: u, .. }] if *u == user("root"));
        assert_eq!(phase(&machine), Phase::Starting);
    }

    #[test]
    fn the_right_answer_authenticates_and_ends_the_request() {
        let mut machine = asking();
        assert_eq!(
            machine.answer(1, Secret::from("pw")),
            [Effect::Send(Secret::from("pw"))]
        );
        assert_eq!(phase(&machine), Phase::Checking);
        let done = machine.heard(1, Heard::Line(Line::Success));
        assert_eq!(
            done,
            [
                Effect::Stop,
                Effect::Done {
                    cookie: cookie("c1"),
                    outcome: Outcome::Authenticated
                }
            ]
        );
        assert_eq!(machine.state(), PolkitState::default());
    }

    #[test]
    fn a_refused_answer_asks_again_with_a_new_helper_and_counts() {
        let mut machine = asking();
        machine.heard(1, Heard::Line(Line::Info("hint".into())));
        machine.answer(1, Secret::from("nope"));
        let again = machine.heard(1, Heard::Line(Line::Failure));
        assert_eq!(
            again,
            [
                Effect::Stop,
                Effect::Start {
                    generation: 2,
                    user: user("alice"),
                    cookie: cookie("c1")
                }
            ]
        );
        let request = machine.state().request.unwrap();
        assert_eq!((request.phase, request.failures), (Phase::Starting, 1));
        // the old helper's last words don't touch the new attempt
        assert_eq!(machine.heard(1, password_prompt()), []);
        assert_eq!(phase(&machine), Phase::Starting);
        machine.heard(2, password_prompt());
        assert_matches!(phase(&machine), Phase::Prompt(_));
        machine.answer(1, Secret::from("nope again"));
        machine.heard(2, Heard::Line(Line::Failure));
        assert_eq!(machine.state().request.unwrap().failures, 2);
    }

    #[test]
    fn what_pam_says_is_kept_oldest_first_bounded_and_cleared_by_an_answer() {
        let mut machine = asking();
        machine.heard(1, Heard::Line(Line::Info("touch".into())));
        machine.heard(1, Heard::Line(Line::Error("no match".into())));
        let notices = machine.state().request.unwrap().notices;
        assert_eq!(
            notices
                .iter()
                .map(|notice| (notice.error, notice.text.as_str()))
                .collect::<Vec<_>>(),
            [(false, "touch"), (true, "no match")]
        );
        for n in 0..MAX_NOTICES {
            machine.heard(1, Heard::Line(Line::Info(n.to_string())));
        }
        let notices = machine.state().request.unwrap().notices;
        assert_eq!(notices.len(), MAX_NOTICES);
        assert_eq!(notices[0].text, "0");
        machine.answer(1, Secret::from("pw"));
        assert_eq!(machine.state().request.unwrap().notices, []);
    }

    #[test]
    fn a_helper_that_gives_up_unasked_fails_the_request_without_a_retry_loop() {
        let mut machine = Machine::new(None, false);
        machine.begin(entry("c1", &["alice"]));
        presented(&mut machine);
        machine.heard(1, Heard::Line(Line::Error("account locked".into())));
        assert_eq!(
            machine.heard(1, Heard::Line(Line::Failure)),
            [Effect::Stop],
            "no new helper"
        );
        let request = machine.state().request.unwrap();
        assert_eq!(request.phase, Phase::Failed);
        assert_eq!(request.error, "account locked");
        assert_eq!(request.failures, 0);
        // the user can still end it
        assert_matches!(
            &machine.cancel_active(1)[..],
            [
                Effect::Stop,
                Effect::Done {
                    outcome: Outcome::Cancelled,
                    ..
                }
            ]
        );
    }

    #[test]
    fn a_helper_that_ends_or_cannot_start_fails_the_request() {
        let mut machine = asking();
        machine.heard(1, Heard::Ended("the helper ended".into()));
        let request = machine.state().request.unwrap();
        assert_eq!(
            (request.phase, request.error.as_str()),
            (Phase::Failed, "the helper ended")
        );
    }

    #[test]
    fn what_ended_the_request_is_an_error_notice() {
        let mut machine = asking();
        machine.heard(1, Heard::Ended("the helper ended".into()));
        let notices = machine.state().request.unwrap().notices;
        assert_eq!(
            notices
                .last()
                .map(|notice| (notice.error, notice.text.as_str())),
            Some((true, "the helper ended"))
        );

        let mut machine = Machine::new(None, false);
        machine.begin(entry("c1", &["alice"]));
        presented(&mut machine);
        machine.heard(1, Heard::Line(Line::Failure));
        let notices = machine.state().request.unwrap().notices;
        assert_eq!(
            notices.last().map(|notice| notice.text.as_str()),
            Some("authentication failed")
        );
    }

    #[test]
    fn a_refusal_names_why_an_answer_isnt_taken() {
        let mut machine = Machine::new(None, false);
        let pw = Secret::from("pw");
        assert_eq!(machine.refusal(1, &pw), Some(Refusal::NoRequest));
        machine.begin(entry("c1", &["alice"]));
        presented(&mut machine);
        assert_eq!(
            machine.refusal(1, &pw),
            Some(Refusal::NoQuestion),
            "no question yet"
        );
        machine.heard(
            1,
            Heard::Line(Line::Prompt(Prompt {
                kind: PromptKind::Secret,
                text: "Password:".into(),
            })),
        );
        assert_eq!(machine.refusal(2, &pw), Some(Refusal::NoRequest));
        assert_eq!(
            machine.refusal(1, &Secret::from("a\nb")),
            Some(Refusal::BadAnswer)
        );
        assert_eq!(machine.refusal(1, &pw), None);
    }

    #[test]
    fn answers_are_taken_only_while_a_question_waits_on_one_line_and_short_enough() {
        let mut machine = Machine::new(None, false);
        assert!(
            machine.answer(1, Secret::from("x")).is_empty(),
            "no request"
        );
        machine.begin(entry("c1", &["alice"]));
        assert!(
            machine.answer(1, Secret::from("x")).is_empty(),
            "the helper hasn't started"
        );
        presented(&mut machine);
        assert!(
            machine.answer(1, Secret::from("x")).is_empty(),
            "the helper hasn't asked"
        );
        machine.heard(1, password_prompt());
        assert_eq!(machine.answer(1, Secret::from("a\nb")), []);
        assert_eq!(machine.answer(1, Secret::from("a\rb")), []);
        assert_eq!(
            machine.answer(1, Secret::from("x".repeat(MAX_ANSWER + 1))),
            []
        );
        assert_eq!(
            machine.answer(1, Secret::from("é".repeat(MAX_ANSWER / 2 + 1))),
            []
        );
        assert_matches!(phase(&machine), Phase::Prompt(_));
        assert_eq!(
            machine
                .answer(1, Secret::from("x".repeat(MAX_ANSWER)))
                .len(),
            1,
            "the longest answer goes"
        );
        assert!(
            machine.answer(1, Secret::from("y")).is_empty(),
            "one answer per question"
        );
    }

    #[test]
    fn choosing_another_identity_starts_over_and_only_among_the_offered() {
        let mut machine = asking();
        machine.answer(1, Secret::from("nope"));
        machine.heard(1, Heard::Line(Line::Error("Authentication failure".into())));
        assert!(
            machine.select(1, &user("mallory")).is_empty(),
            "not offered"
        );
        assert!(
            machine.select(1, &user("alice")).is_empty(),
            "already chosen"
        );
        let effects = machine.select(1, &user("root"));
        assert_eq!(
            effects,
            [
                Effect::Stop,
                Effect::Start {
                    generation: 2,
                    user: user("root"),
                    cookie: cookie("c1")
                }
            ]
        );
        let request = machine.state().request.unwrap();
        assert_eq!(request.identity, user("root"));
        assert_eq!((request.phase, request.failures), (Phase::Starting, 0));
    }

    #[test]
    fn requests_queue_and_the_next_starts_when_one_ends() {
        let mut machine = asking();
        assert_eq!(machine.begin(entry("c2", &["alice"])), []);
        assert_eq!(machine.begin(entry("c3", &["alice"])), []);
        assert_eq!(machine.state().queued, 2);
        // polkitd withdraws a waiting one
        assert_eq!(
            machine.cancel(&cookie("c3")),
            [Effect::Done {
                cookie: cookie("c3"),
                outcome: Outcome::Cancelled
            }]
        );
        let next = machine.cancel_active(1);
        assert_eq!(
            next,
            [
                Effect::Stop,
                Effect::Done {
                    cookie: cookie("c1"),
                    outcome: Outcome::Cancelled
                },
            ]
        );
        assert_eq!(
            presented(&mut machine),
            [Effect::Start {
                generation: 2,
                user: user("alice"),
                cookie: cookie("c2")
            }]
        );
        assert_eq!(machine.state().queued, 0);
        assert_eq!(machine.cancel(&cookie("unknown")), []);
    }

    #[test]
    fn a_request_polkitd_cancels_ends_with_a_stop() {
        let mut machine = asking();
        let effects = machine.cancel(&cookie("c1"));
        assert_eq!(effects[0], Effect::Stop);
        assert_matches!(
            effects[1],
            Effect::Done {
                outcome: Outcome::Cancelled,
                ..
            }
        );
        assert_eq!(machine.state(), PolkitState::default());
    }

    #[test]
    fn bad_requests_are_answered_failed_and_change_nothing() {
        let mut machine = asking();
        let failed = |effects: Vec<Effect>| {
            matches!(
                &effects[..],
                [Effect::Done {
                    outcome: Outcome::Failed(_),
                    ..
                }]
            )
        };
        assert!(
            failed(machine.begin(entry("c1", &["alice"]))),
            "same cookie"
        );
        assert!(failed(machine.begin(entry("c9", &[]))), "no identity");
        for n in 0..MAX_REQUESTS {
            machine.begin(entry(&format!("q{n}"), &["alice"]));
        }
        assert!(failed(machine.begin(entry("late", &["alice"]))), "too many");
        assert_eq!(machine.state().queued as usize, MAX_REQUESTS - 1);
    }

    #[test]
    fn cancelling_everything_ends_the_active_request_and_those_behind_it() {
        let mut machine = Machine::new(None, false);
        machine.begin(entry("c1", &["alice"]));
        machine.begin(entry("c2", &["alice"]));
        let effects = machine.cancel_all();
        assert_eq!(effects.len(), 3, "{effects:?}");
        assert_eq!(effects[0], Effect::Stop);
        assert!(effects[1..].iter().all(|effect| matches!(
            effect,
            Effect::Done {
                outcome: Outcome::Cancelled,
                ..
            }
        )));
        assert_eq!(machine.state(), PolkitState::default());
        assert_eq!(machine.awaiting_presentation(), None);
    }

    #[test]
    fn a_later_run_numbers_its_requests_after_the_earlier_ones() {
        let mut machine = Machine::new(None, false);
        machine.begin(entry("one", &["alice"]));
        assert_eq!(machine.last_id(), 1);
        let mut later = Machine::new(None, false).numbered_after(machine.last_id());
        later.begin(entry("two", &["alice"]));
        assert_eq!(later.last_id(), 2);
    }

    #[test]
    fn a_request_made_while_locked_starts_no_helper_until_the_unlock() {
        let mut machine = Machine::new(Some(user("alice")), true);
        assert_eq!(machine.begin(entry("c1", &["alice"])), [], "no helper");
        assert_eq!(machine.state(), PolkitState::default(), "nothing to show");
        assert_eq!(machine.locked(false), [], "published first");
        assert_eq!(
            presented(&mut machine),
            [Effect::Start {
                generation: 1,
                user: user("alice"),
                cookie: cookie("c1")
            }]
        );
        assert_eq!(phase(&machine), Phase::Starting);
    }

    #[test]
    fn a_lock_stops_the_helper_and_the_request_starts_over_after_the_unlock() {
        let mut machine = asking();
        machine.answer(1, Secret::from("half"));
        assert_eq!(machine.locked(true), [Effect::Stop]);
        assert_eq!(machine.state(), PolkitState::default(), "no dialog");
        // the stopped helper's last words, and an answer sent into the lock, reach nothing
        assert_eq!(machine.heard(1, Heard::Line(Line::Success)), []);
        assert_eq!(machine.answer(1, Secret::from("typed")), []);
        // the queue moves on only after the unlock too
        assert_eq!(machine.begin(entry("c2", &["alice"])), []);
        assert_eq!(machine.cancel_active(1), [], "no active request to end");
        assert_eq!(machine.locked(true), [], "locked twice changes nothing");
        assert_eq!(machine.locked(false), [], "published first");
        let resumed = presented(&mut machine);
        assert_eq!(
            resumed,
            [Effect::Start {
                generation: 2,
                user: user("alice"),
                cookie: cookie("c1")
            }]
        );
        assert_eq!(machine.state().request.unwrap().failures, 0);
        assert_eq!(machine.state().queued, 1);
    }

    #[test]
    fn the_next_request_waits_for_the_unlock_when_the_lock_comes_as_one_ends() {
        let mut machine = asking();
        machine.begin(entry("c2", &["alice"]));
        machine.locked(true);
        let effects = machine.cancel(&cookie("c1"));
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::Start { .. })),
            "{effects:?}"
        );
        assert_eq!(machine.state(), PolkitState::default());
        assert_eq!(machine.locked(false), []);
        assert_matches!(
            &presented(&mut machine)[..],
            [Effect::Start { cookie: c, .. }] if *c == cookie("c2")
        );
    }

    #[test]
    fn lines_with_no_request_are_dropped() {
        let mut machine = Machine::new(None, false);
        assert_eq!(machine.heard(1, Heard::Line(Line::Success)), []);
        assert_eq!(machine.select(1, &user("alice")), []);
        assert_eq!(machine.cancel_active(1), []);
    }

    #[test]
    fn an_answer_typed_for_a_request_polkitd_replaced_reaches_nothing() {
        let mut machine = asking();
        machine.begin(entry("c2", &["alice"]));
        let stale = machine.state().request.unwrap().id;
        // polkitd cancels the request the user is typing for, and the next one takes its place
        machine.cancel(&cookie("c1"));
        presented(&mut machine);
        machine.heard(2, password_prompt());
        let current = machine.state().request.unwrap().id;
        assert_ne!(stale, 0);
        assert_eq!(machine.state().request.unwrap().identity, user("alice"));
        assert_eq!(machine.answer(1, Secret::from("pw")), [], "the old request");
        assert_eq!(machine.select(1, &user("root")), [], "the old request");
        assert_eq!(machine.cancel_active(1), [], "the old request");
        assert_matches!(phase(&machine), Phase::Prompt(_), "untouched");
        assert_eq!(
            machine.answer(current, Secret::from("pw")),
            [Effect::Send(Secret::from("pw"))]
        );
    }

    #[test]
    fn requests_have_numbers_that_count_up_from_one() {
        let mut machine = Machine::new(None, false);
        machine.begin(entry("c1", &["alice"]));
        machine.begin(entry("c2", &["alice"]));
        assert_eq!(machine.state().request.unwrap().id, 1);
        machine.cancel_active(1);
        assert_eq!(machine.state().request.unwrap().id, 2);
    }

    #[test]
    fn the_helper_starts_when_the_dialog_was_presented_and_not_before() {
        let mut machine = Machine::new(Some(user("alice")), false);
        assert_eq!(machine.begin(entry("c1", &["alice"])), []);
        // the request shows now
        let request = machine.state().request.unwrap();
        assert_eq!((request.id, request.phase), (1, Phase::Starting));
        assert_eq!(machine.awaiting_presentation(), Some(1));
        assert_eq!(machine.presented(2), [], "another request's presentation");
        assert_eq!(machine.awaiting_presentation(), Some(1));
        assert_eq!(
            machine.presented(1),
            [Effect::Start {
                generation: 1,
                user: user("alice"),
                cookie: cookie("c1")
            }]
        );
        assert_eq!(machine.awaiting_presentation(), None);
        assert_eq!(machine.presented(1), [], "one helper");
    }

    #[test]
    fn a_request_that_ends_while_it_waits_for_its_presentation_starts_no_helper() {
        let mut machine = Machine::new(None, false);
        machine.begin(entry("c1", &["alice"]));
        machine.begin(entry("c2", &["alice"]));
        machine.cancel(&cookie("c1"));
        assert_eq!(
            machine.awaiting_presentation(),
            Some(2),
            "the next one waits"
        );
        assert_eq!(machine.presented(1), [], "the first one's presentation");
        machine.cancel_all();
        assert_eq!(machine.awaiting_presentation(), None);
        assert_eq!(machine.presented(2), []);
    }

    #[test]
    fn a_new_attempt_of_a_shown_request_starts_at_once() {
        let mut machine = asking();
        machine.answer(1, Secret::from("nope"));
        let again = machine.heard(1, Heard::Line(Line::Failure));
        assert_matches!(&again[..], [Effect::Stop, Effect::Start { .. }]);
        assert_eq!(machine.awaiting_presentation(), None);
        let other = machine.select(1, &user("root"));
        assert_matches!(&other[..], [Effect::Stop, Effect::Start { .. }]);
    }

    #[test]
    fn a_presentation_after_the_lock_began_starts_no_helper() {
        let mut machine = Machine::new(Some(user("alice")), false);
        machine.begin(entry("c1", &["alice"]));
        assert_eq!(machine.awaiting_presentation(), Some(1));
        machine.locked(true);
        assert_eq!(machine.awaiting_presentation(), None);
        assert_eq!(
            machine.presented(1),
            [],
            "the dialog was seen before the lock"
        );
        assert_eq!(machine.locked(false), []);
        assert_eq!(
            machine.awaiting_presentation(),
            Some(1),
            "asked again after the unlock"
        );
    }

    #[test]
    fn a_cancel_that_outran_its_call_cancels_the_call_when_it_comes() {
        let mut machine = Machine::new(None, false);
        assert_eq!(machine.cancel(&cookie("early")), []);
        assert_eq!(
            machine.begin(entry("early", &["alice"])),
            [Effect::Done {
                cookie: cookie("early"),
                outcome: Outcome::Cancelled
            }]
        );
        assert_eq!(machine.state(), PolkitState::default(), "no dialog for it");
        // each cancel counts once
        assert_eq!(machine.begin(entry("early", &["alice"])), []);
        assert_eq!(machine.state().request.unwrap().id, 1);
    }

    #[test]
    fn only_the_latest_early_cancels_are_remembered() {
        let mut machine = Machine::new(None, false);
        for n in 0..=MAX_EARLY_CANCELS {
            machine.cancel(&cookie(&format!("c{n}")));
        }
        assert_eq!(
            machine.begin(entry("c0", &["alice"])),
            [],
            "the earliest isn't remembered"
        );
        let last = format!("c{MAX_EARLY_CANCELS}");
        assert_matches!(
            &machine.begin(entry(&last, &["alice"]))[..],
            [Effect::Done {
                outcome: Outcome::Cancelled,
                ..
            }]
        );
    }

    #[test]
    fn the_earliest_early_cancel_is_kept_until_the_limit_is_passed() {
        let mut machine = Machine::new(None, false);
        for n in 0..MAX_EARLY_CANCELS {
            machine.cancel(&cookie(&format!("c{n}")));
        }
        assert_matches!(
            &machine.begin(entry("c0", &["alice"]))[..],
            [Effect::Done {
                outcome: Outcome::Cancelled,
                ..
            }]
        );
    }

    #[test]
    fn an_unlock_while_a_request_is_asking_starts_nothing_more() {
        let mut machine = asking();
        assert_eq!(machine.locked(false), []);
        assert_matches!(phase(&machine), Phase::Prompt(_));
    }
}
