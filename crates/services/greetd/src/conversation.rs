//! The login with greetd as a state machine without I/O: the actions and greetd's answers go in,
//! the request to send next comes out, and [`Stage`] says where it stands.
//!
//! One request is in flight at a time, since greetd answers a connection's requests in order and
//! works on one before reading the next. A login begun or cancelled while greetd works replaces
//! what greetd's answer would have led to: once it arrives, the conversation cancels what greetd
//! holds, then begins the new login.
//!
//! # Notes
//!
//! - **The login** is `Idle`, `Busy`, `Prompt` (the question's kind and text), `Authenticated`,
//!   `Started`, or `Failed` (an `auth` refusal or another error, with greetd's description). The
//!   actions are absolute. `login(user, password)` begins a login, ending the one under way; the
//!   password answers PAM's first secret question, while a visible question before it shows as a
//!   prompt. `answer` answers the shown question and is dropped without one. `start` starts the
//!   session once PAM accepts the user, at once when it already has, so a config sends `login`
//!   and `start` from one key press without reacting to state changes (Slint's `changed`
//!   callbacks are discouraged). `cancel` goes back to `Idle`.
//! - **PAM's info and error messages** are acknowledged at once (`response: null`) and collected as
//!   notices, oldest first: what a security key or a second factor asks for, or why an account is
//!   locked. They're kept when the login fails and emptied by the next `login` or `cancel`.
//! - **Failures:** greetd's `error` fails the login, and the service cancels it with greetd, as
//!   agreety does: a login greetd still holds would refuse the next `create_session` as "already
//!   being configured". A login or cancel while greetd works (a module waiting for a key's touch)
//!   waits for greetd's answer, then cancels what greetd holds and begins the latest login; greetd
//!   reads nothing until it answers. `Started` is final: greetd has scheduled the session, which no
//!   cancel stops.
//! - **Starting:** greetd joins `cmd` with spaces and runs it through `sh -c`, so the session's
//!   `Exec` line goes as one string and keeps its quoting. The environment adds
//!   `XDG_SESSION_TYPE=wayland`, `XDG_SESSION_DESKTOP` (the desktop file's id), and
//!   `XDG_CURRENT_DESKTOP` (`DesktopNames` joined with `:`). greetd starts the session once the
//!   greeter's process, the compositor it ran, exits, and terminates it after 5 s.

use atria_core::{MAX_NAME_CHARS, MAX_TEXT_CHARS, Secret, bounded_line};
use tracing::debug;

use crate::ipc::{AuthMessageType, ErrorType, Request, Response};
use crate::state::{
    Failure, FailureKind, Notice, NoticeKind, Prompt, PromptKind, Session, SessionId, Stage,
    UserName,
};

/// The most notices a login keeps; a module that talks more loses its oldest.
const MAX_NOTICES: usize = 16;

#[derive(Debug, Default)]
pub(crate) struct Conversation {
    login: Stage,
    notices: Vec<Notice>,
    /// greetd may hold a login: one was created and not cancelled since.
    configuring: bool,
    in_flight: Option<Sent>,
    /// What to do once greetd is free, instead of what its answer leads to.
    next: Option<Next>,
    /// The answer to PAM's first secret question, given with the login.
    secret: Option<Secret>,
    /// The session to start once authenticated.
    start: Option<Session>,
}

/// The request greetd is working on.
#[derive(Debug)]
enum Sent {
    Create { user: UserName },
    Answer { user: UserName },
    Start { user: UserName, session: SessionId },
    Cancel,
}

#[derive(Debug)]
enum Next {
    /// No login: cancel what greetd holds.
    Idle,
    /// Cancel what greetd holds, then begin a login for the user.
    Begin(UserName),
}

impl Conversation {
    pub(crate) fn login(&self) -> &Stage {
        &self.login
    }

    pub(crate) fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// Whether a request waits for greetd's answer.
    pub(crate) fn waiting(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Begins a login for `user`, ending the one under way. `secret` answers PAM's first secret
    /// question, so a password typed before PAM asks needn't wait for the question.
    pub(crate) fn begin(&mut self, user: UserName, secret: Option<Secret>) -> Option<Request> {
        if self.started() {
            debug!("a session is starting, dropped a login");
            return None;
        }
        self.notices.clear();
        self.secret = secret;
        self.start = None;
        self.login = Stage::Busy { user: user.clone() };
        self.next = Some(Next::Begin(user));
        self.proceed()
    }

    /// Answers the question PAM asks. Without one, the answer is dropped.
    pub(crate) fn answer(&mut self, text: Secret) -> Option<Request> {
        let Stage::Prompt { user, .. } = &self.login else {
            debug!("no question to answer, dropped an answer");
            return None;
        };
        let user = user.clone();
        self.login = Stage::Busy { user: user.clone() };
        Some(self.respond(user, Some(text)))
    }

    /// Starts `session` once the user is authenticated: now if they are, else when PAM accepts
    /// them. Without a login under way, it's dropped.
    pub(crate) fn start(&mut self, session: Session) -> Option<Request> {
        match &self.login {
            Stage::Authenticated { user } => {
                let user = user.clone();
                self.login = Stage::Busy { user: user.clone() };
                Some(self.launch(user, session))
            }
            Stage::Busy { .. } | Stage::Prompt { .. } => {
                self.start = Some(session);
                None
            }
            Stage::Idle | Stage::Started { .. } | Stage::Failed { .. } => {
                debug!("no login to start a session for, dropped a start");
                None
            }
        }
    }

    /// Ends the login under way.
    pub(crate) fn cancel(&mut self) -> Option<Request> {
        if self.started() {
            debug!("a session is starting, dropped a cancel");
            return None;
        }
        self.notices.clear();
        self.secret = None;
        self.start = None;
        self.login = Stage::Idle;
        self.next = Some(Next::Idle);
        self.proceed()
    }

    /// Takes greetd's answer to the request in flight.
    pub(crate) fn receive(&mut self, response: Response) -> Option<Request> {
        match self.in_flight.take()? {
            Sent::Cancel => {
                // greetd's cancel drops its login before it can fail
                self.configuring = false;
                self.proceed()
            }
            Sent::Start { user, session } => self.started_or_failed(user, session, response),
            Sent::Create { .. } | Sent::Answer { .. } if self.next.is_some() => self.proceed(),
            Sent::Create { user } | Sent::Answer { user } => self.converse(user, response),
        }
    }

    fn started(&self) -> bool {
        matches!(self.login, Stage::Started { .. })
    }

    /// Does what `next` asks unless greetd is working.
    fn proceed(&mut self) -> Option<Request> {
        if self.in_flight.is_some() {
            return None;
        }
        match self.next.take()? {
            Next::Idle if self.configuring => Some(self.send(Sent::Cancel, Request::CancelSession)),
            Next::Idle => None,
            Next::Begin(user) if self.configuring => {
                self.next = Some(Next::Begin(user));
                Some(self.send(Sent::Cancel, Request::CancelSession))
            }
            Next::Begin(user) => {
                self.configuring = true;
                let request = Request::CreateSession {
                    username: user.0.clone(),
                };
                Some(self.send(Sent::Create { user }, request))
            }
        }
    }

    fn converse(&mut self, user: UserName, response: Response) -> Option<Request> {
        match response {
            Response::AuthMessage {
                auth_message_type,
                auth_message,
            } => {
                // a PAM module's text is shown as it wrote it: no control or bidirectional characters
                let text = |max_chars| bounded_line(&auth_message, max_chars).trim().to_owned();
                match auth_message_type {
                    AuthMessageType::Secret => {
                        if let Some(secret) = self.secret.take() {
                            return Some(self.respond(user, Some(secret)));
                        }
                        self.ask(user, PromptKind::Secret, text(MAX_NAME_CHARS));
                        None
                    }
                    AuthMessageType::Visible => {
                        self.ask(user, PromptKind::Visible, text(MAX_NAME_CHARS));
                        None
                    }
                    AuthMessageType::Info => {
                        Some(self.notice(user, NoticeKind::Info, text(MAX_TEXT_CHARS)))
                    }
                    AuthMessageType::Error => {
                        Some(self.notice(user, NoticeKind::Error, text(MAX_TEXT_CHARS)))
                    }
                }
            }
            Response::Success => {
                if let Some(session) = self.start.take() {
                    return Some(self.launch(user, session));
                }
                self.login = Stage::Authenticated { user };
                None
            }
            Response::Error {
                error_type,
                description,
            } => self.fail(user, failure(error_type, description)),
        }
    }

    fn started_or_failed(
        &mut self,
        user: UserName,
        session: SessionId,
        response: Response,
    ) -> Option<Request> {
        match response {
            // a scheduled session can't be cancelled: it starts once the greeter exits
            Response::Success => {
                self.configuring = false;
                self.next = None;
                self.login = Stage::Started { user, session };
                None
            }
            _ if self.next.is_some() => self.proceed(),
            Response::Error {
                error_type,
                description,
            } => self.fail(user, failure(error_type, description)),
            Response::AuthMessage { .. } => self.fail(
                user,
                Failure {
                    kind: FailureKind::Error,
                    message: "greetd asked a question after authentication".into(),
                },
            ),
        }
    }

    fn ask(&mut self, user: UserName, kind: PromptKind, text: String) {
        self.login = Stage::Prompt {
            user,
            prompt: Prompt { kind, text },
        };
    }

    fn notice(&mut self, user: UserName, kind: NoticeKind, text: String) -> Request {
        if self.notices.len() >= MAX_NOTICES {
            self.notices.remove(0);
        }
        self.notices.push(Notice { kind, text });
        self.respond(user, None)
    }

    fn respond(&mut self, user: UserName, response: Option<Secret>) -> Request {
        self.send(
            Sent::Answer { user },
            Request::PostAuthMessageResponse { response },
        )
    }

    fn launch(&mut self, user: UserName, session: Session) -> Request {
        let request = Request::StartSession {
            // greetd joins it with spaces for `sh -c`: one string keeps the Exec line's quoting
            cmd: vec![session.command.clone()],
            env: environment(&session),
        };
        self.send(
            Sent::Start {
                user,
                session: session.id,
            },
            request,
        )
    }

    /// Ends the login as failed, cancelling what greetd may still hold.
    fn fail(&mut self, user: UserName, failure: Failure) -> Option<Request> {
        self.login = Stage::Failed { user, failure };
        self.secret = None;
        self.start = None;
        self.next = Some(Next::Idle);
        self.proceed()
    }

    fn send(&mut self, sent: Sent, request: Request) -> Request {
        self.in_flight = Some(sent);
        request
    }
}

fn failure(error_type: ErrorType, description: String) -> Failure {
    Failure {
        kind: match error_type {
            ErrorType::AuthError => FailureKind::Auth,
            ErrorType::Error => FailureKind::Error,
        },
        message: description,
    }
}

/// What a display manager tells a Wayland session about itself.
fn environment(session: &Session) -> Vec<String> {
    let mut env = vec![
        "XDG_SESSION_TYPE=wayland".to_owned(),
        format!("XDG_SESSION_DESKTOP={}", session.id),
    ];
    if !session.desktop_names.is_empty() {
        env.push(format!(
            "XDG_CURRENT_DESKTOP={}",
            session.desktop_names.join(":")
        ));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    /// No request.
    const NOTHING: &str = "nothing";

    /// A request as the tests compare it: its JSON, which shows the secrets `Debug` hides.
    fn json(request: Option<Request>) -> String {
        request.map_or_else(
            || NOTHING.to_owned(),
            |request| serde_json::to_string(&request).unwrap(),
        )
    }

    fn create(user: &str) -> String {
        format!(r#"{{"type":"create_session","username":"{user}"}}"#)
    }

    fn respond(answer: Option<&str>) -> String {
        let answer = answer.map_or("null".to_owned(), |answer| format!(r#""{answer}""#));
        format!(r#"{{"type":"post_auth_message_response","response":{answer}}}"#)
    }

    fn cancel() -> String {
        r#"{"type":"cancel_session"}"#.to_owned()
    }

    fn start_sway() -> String {
        r#"{"type":"start_session","cmd":["sway --unsupported-gpu"],"env":["XDG_SESSION_TYPE=wayland","XDG_SESSION_DESKTOP=sway","XDG_CURRENT_DESKTOP=sway:wlroots"]}"#
            .to_owned()
    }

    fn sway() -> Session {
        Session {
            id: SessionId("sway".into()),
            name: "Sway".into(),
            command: "sway --unsupported-gpu".into(),
            desktop_names: vec!["sway".into(), "wlroots".into()],
        }
    }

    fn user(name: &str) -> UserName {
        UserName(name.into())
    }

    fn secret(text: &str) -> Secret {
        Secret::from(text)
    }

    fn ask(kind: AuthMessageType, text: &str) -> Response {
        Response::AuthMessage {
            auth_message_type: kind,
            auth_message: text.into(),
        }
    }

    fn auth_error() -> Response {
        Response::Error {
            error_type: ErrorType::AuthError,
            description: "Authentication failure".into(),
        }
    }

    fn busy(name: &str) -> Stage {
        Stage::Busy { user: user(name) }
    }

    fn prompt(name: &str, kind: PromptKind, text: &str) -> Stage {
        Stage::Prompt {
            user: user(name),
            prompt: Prompt {
                kind,
                text: text.into(),
            },
        }
    }

    fn started(name: &str) -> Stage {
        Stage::Started {
            user: user(name),
            session: SessionId("sway".into()),
        }
    }

    #[test]
    fn a_password_given_with_the_login_answers_the_first_secret_question() {
        let mut c = Conversation::default();
        assert_eq!(
            json(c.begin(user("alice"), Some(secret("hunter2")))),
            create("alice")
        );
        assert_eq!(json(c.start(sway())), NOTHING);
        assert_eq!(c.login(), &busy("alice"));
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Secret, "Password: "))),
            respond(Some("hunter2"))
        );
        assert_eq!(c.login(), &busy("alice"));
        assert_eq!(json(c.receive(Response::Success)), start_sway());
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(c.login(), &started("alice"));
        assert!(!c.waiting());
    }

    #[test]
    fn a_question_is_shown_answered_and_the_session_started_after() {
        let mut c = Conversation::default();
        assert_eq!(json(c.begin(user("alice"), None)), create("alice"));
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Secret, "Password: "))),
            NOTHING
        );
        assert_eq!(c.login(), &prompt("alice", PromptKind::Secret, "Password:"));
        assert!(!c.waiting());
        assert_eq!(json(c.answer(secret("hunter2"))), respond(Some("hunter2")));
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(
            c.login(),
            &Stage::Authenticated {
                user: user("alice")
            }
        );
        assert_eq!(json(c.start(sway())), start_sway());
        assert_eq!(c.login(), &busy("alice"));
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(c.login(), &started("alice"));
    }

    #[test]
    fn a_blank_question_is_a_prompt_with_no_text() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        assert_eq!(json(c.receive(ask(AuthMessageType::Secret, "  "))), NOTHING);
        assert_eq!(c.login(), &prompt("alice", PromptKind::Secret, ""));
    }

    #[test]
    fn a_flood_of_notices_keeps_the_newest_sixteen() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        for number in 0..MAX_NOTICES + 5 {
            let message = format!("line {number}");
            assert_eq!(
                json(c.receive(ask(AuthMessageType::Info, &message))),
                respond(None)
            );
        }
        assert_eq!(c.notices().len(), MAX_NOTICES);
        assert_eq!(c.notices()[0].text, "line 5");
        assert_eq!(c.notices()[MAX_NOTICES - 1].text, "line 20");
    }

    #[test]
    fn a_modules_text_has_no_bidirectional_or_control_characters() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        c.receive(ask(AuthMessageType::Info, "a\u{202e}b\u{1b}c"));
        assert_eq!(c.notices()[0].text, "abc");
        c.receive(ask(AuthMessageType::Secret, "Pass\u{2067}word\u{7}: "));
        assert_eq!(c.login(), &prompt("alice", PromptKind::Secret, "Password:"));
    }

    #[test]
    fn info_and_error_messages_become_notices_and_are_acknowledged() {
        let mut c = Conversation::default();
        c.begin(user("alice"), Some(secret("hunter2")));
        c.receive(ask(AuthMessageType::Secret, "Password: "));
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Info, "Touch your key "))),
            respond(None)
        );
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Error, "Key not found"))),
            respond(None)
        );
        // the password went to the first secret question; the second is the user's
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Secret, "Verification code: "))),
            NOTHING
        );
        assert_eq!(
            c.login(),
            &prompt("alice", PromptKind::Secret, "Verification code:")
        );
        assert_eq!(
            c.notices(),
            [
                Notice {
                    kind: NoticeKind::Info,
                    text: "Touch your key".into()
                },
                Notice {
                    kind: NoticeKind::Error,
                    text: "Key not found".into()
                }
            ]
        );
        assert_eq!(json(c.answer(secret("123456"))), respond(Some("123456")));
    }

    #[test]
    fn a_visible_question_is_the_users_and_the_password_waits_for_a_secret_one() {
        let mut c = Conversation::default();
        c.begin(user("carol"), Some(secret("hunter2")));
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Visible, "Token serial: "))),
            NOTHING
        );
        assert_eq!(
            c.login(),
            &prompt("carol", PromptKind::Visible, "Token serial:")
        );
        assert_eq!(json(c.answer(secret("ABC"))), respond(Some("ABC")));
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Secret, "Password: "))),
            respond(Some("hunter2"))
        );
    }

    #[test]
    fn a_refusal_fails_the_login_cancels_it_with_greetd_and_keeps_the_notices() {
        let mut c = Conversation::default();
        c.begin(user("alice"), Some(secret("wrong")));
        c.receive(ask(AuthMessageType::Secret, "Password: "));
        c.receive(ask(AuthMessageType::Error, "2 failed attempts"));
        assert_eq!(json(c.receive(auth_error())), cancel());
        let failed = Stage::Failed {
            user: user("alice"),
            failure: Failure {
                kind: FailureKind::Auth,
                message: "Authentication failure".into(),
            },
        };
        assert_eq!(c.login(), &failed);
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(c.login(), &failed);
        assert_eq!(c.notices().len(), 1);

        // greetd holds nothing now: the next login begins at once
        assert_eq!(
            json(c.begin(user("alice"), Some(secret("hunter2")))),
            create("alice")
        );
        assert_eq!(c.notices(), []);
    }

    #[test]
    fn other_errors_fail_as_errors() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        c.receive(Response::Error {
            error_type: ErrorType::Error,
            description: "a session is already being configured".into(),
        });
        assert_matches!(
            c.login(),
            Stage::Failed {
                failure: Failure {
                    kind: FailureKind::Error,
                    ..
                },
                ..
            }
        );
    }

    #[test]
    fn a_session_greetd_refuses_to_start_fails_the_login() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        c.receive(Response::Success);
        c.start(sway());
        let refused = Response::Error {
            error_type: ErrorType::Error,
            description: "session is not ready".into(),
        };
        assert_eq!(json(c.receive(refused)), cancel());
        assert_matches!(c.login(), Stage::Failed { .. });
    }

    #[test]
    fn a_refused_start_gives_way_to_the_login_that_waits() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        c.receive(Response::Success);
        c.start(sway());
        assert_eq!(json(c.begin(user("bob"), None)), NOTHING);
        let refused = Response::Error {
            error_type: ErrorType::Error,
            description: "session is not ready".into(),
        };
        assert_eq!(json(c.receive(refused)), cancel());
        assert_eq!(c.login(), &busy("bob"));
        assert_eq!(json(c.receive(Response::Success)), create("bob"));
    }

    #[test]
    fn cancel_ends_the_login_with_greetd() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        c.receive(ask(AuthMessageType::Secret, "Password: "));
        assert_eq!(json(c.cancel()), cancel());
        assert_eq!(c.login(), &Stage::Idle);
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(c.login(), &Stage::Idle);
        assert_eq!(json(c.begin(user("alice"), None)), create("alice"));
    }

    #[test]
    fn cancel_without_a_login_sends_nothing() {
        let mut c = Conversation::default();
        assert_eq!(json(c.cancel()), NOTHING);
        assert!(!c.waiting());
    }

    #[test]
    fn a_login_while_one_waits_on_a_question_cancels_that_one_first() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        c.receive(ask(AuthMessageType::Secret, "Password: "));
        assert_eq!(json(c.begin(user("bob"), None)), cancel());
        assert_eq!(c.login(), &busy("bob"));
        assert_eq!(json(c.receive(Response::Success)), create("bob"));
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Secret, "Password: "))),
            NOTHING
        );
        assert_eq!(c.login(), &prompt("bob", PromptKind::Secret, "Password:"));
    }

    #[test]
    fn a_login_while_greetd_works_waits_for_its_answer_then_replaces_the_old_one() {
        let mut c = Conversation::default();
        c.begin(user("alice"), Some(secret("alices")));
        c.start(sway());
        assert_eq!(json(c.begin(user("bob"), Some(secret("bobs")))), NOTHING);
        assert_eq!(
            json(c.begin(user("carol"), Some(secret("carols")))),
            NOTHING
        );
        assert_eq!(c.login(), &busy("carol"));
        // alice's question is dropped, her login cancelled, and only the last login begins
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Secret, "Password: "))),
            cancel()
        );
        assert_eq!(json(c.receive(Response::Success)), create("carol"));
        assert_eq!(
            json(c.receive(ask(AuthMessageType::Secret, "Password: "))),
            respond(Some("carols"))
        );
        // the start went with alice's login
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(
            c.login(),
            &Stage::Authenticated {
                user: user("carol")
            }
        );
    }

    #[test]
    fn a_cancel_while_greetd_works_waits_for_its_answer() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        assert_eq!(json(c.cancel()), NOTHING);
        assert_eq!(c.login(), &Stage::Idle);
        assert_eq!(json(c.receive(Response::Success)), cancel());
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(c.login(), &Stage::Idle);
        assert!(!c.waiting());
    }

    #[test]
    fn answers_and_starts_without_their_moment_are_dropped() {
        let mut c = Conversation::default();
        assert_eq!(json(c.answer(secret("hunter2"))), NOTHING);
        assert_eq!(json(c.start(sway())), NOTHING);
        c.begin(user("alice"), None);
        // greetd hasn't asked yet
        assert_eq!(json(c.answer(secret("hunter2"))), NOTHING);
        assert_eq!(c.login(), &busy("alice"));
    }

    #[test]
    fn a_started_session_is_final() {
        let mut c = Conversation::default();
        c.begin(user("alice"), None);
        c.receive(Response::Success);
        c.start(sway());
        // the session started: a cancel meanwhile can't stop it
        assert_eq!(json(c.cancel()), NOTHING);
        assert_eq!(json(c.receive(Response::Success)), NOTHING);
        assert_eq!(c.login(), &started("alice"));
        assert_eq!(json(c.begin(user("bob"), None)), NOTHING);
        assert_eq!(json(c.cancel()), NOTHING);
        assert_eq!(c.login(), &started("alice"));
    }

    #[test]
    fn a_session_without_desktop_names_sets_no_current_desktop() {
        let session = Session {
            desktop_names: Vec::new(),
            ..sway()
        };
        assert_eq!(
            environment(&session),
            ["XDG_SESSION_TYPE=wayland", "XDG_SESSION_DESKTOP=sway"]
        );
    }
}
