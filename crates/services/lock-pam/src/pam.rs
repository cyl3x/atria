//! PAM's `authenticate` for one user and one method, with the lock's conversation rules.

use std::cell::Cell;
use std::ffi::{OsStr, OsString};

use atria_core::Secret;
use atria_lock::MessageKind;
use atria_lock::helper::{self, MethodEnd};
use nonstick::{
    AuthnFlags, BaseFlags, BinaryData, ConversationAdapter, CredAction, ErrorCode,
    Result as PamResult, Transaction, TransactionBuilder,
};

/// Runs `service`'s `authenticate` for `user` as one method of the lock. No account management:
/// it would refuse a user whose password expired, and the user is logged in already. A success
/// is followed by `setcred(REFRESH)`, which renews tickets; its failure is logged, never a refusal.
///
/// PAM's messages go to `report` as they come, and a question goes to `ask` (echoed or not, and
/// its label), whose answer is PAM's; `None` fails the conversation. A `passive` method answers
/// every question, of any style, with a conversation error at once and ends as
/// [`MethodEnd::Failed`] whatever the stack then says: a module that waited for an answer would
/// hold its reader or camera until the deadline. So does a flood of more than
/// [`helper::MAX_MESSAGES`] messages; the ones after the limit aren't reported.
pub(crate) fn method(
    service: &str,
    user: &str,
    passive: bool,
    report: impl Fn(MessageKind, &str),
    ask: impl Fn(bool, &str) -> Option<Secret>,
) -> MethodEnd {
    let prompted = Cell::new(false);
    let messages = Cell::new(0_usize);
    let conversation = Conversation {
        passive,
        report: &report,
        ask: &ask,
        prompted: &prompted,
        messages: &messages,
    };
    let result = TransactionBuilder::new_with_service(service)
        .username(user)
        .build(conversation.into_conversation())
        .and_then(|mut transaction| {
            transaction.authenticate(AuthnFlags::empty())?;
            // the unlock stands: a module that can't refresh has no say in it
            if let Err(error) = transaction.set_credentials(CredAction::Refresh, BaseFlags::empty())
            {
                tracing::info!(service, %error, "PAM could not refresh the credentials");
            }
            Ok(())
        });
    method_end(
        result,
        prompted.get(),
        messages.get() > helper::MAX_MESSAGES,
    )
}

/// PAM's questions and messages during one method.
struct Conversation<'a, R, A> {
    passive: bool,
    report: &'a R,
    ask: &'a A,
    /// Whether a question went unanswered: a passive method's, or one of a style the helper
    /// can't ask.
    prompted: &'a Cell<bool>,
    messages: &'a Cell<usize>,
}

impl<R: Fn(MessageKind, &str), A: Fn(bool, &str) -> Option<Secret>> Conversation<'_, R, A> {
    fn question(&self, echo: bool, request: &OsStr) -> PamResult<OsString> {
        if self.passive {
            return self.refuse();
        }
        match (self.ask)(echo, &request.to_string_lossy()) {
            // nonstick takes the OsString and frees it without wiping it: this copy can't be
            // ours to wipe; the helper's memory is protected for it
            Some(answer) => Ok(OsString::from(answer.expose())),
            None => Err(ErrorCode::ConversationError),
        }
    }

    fn refuse<T>(&self) -> PamResult<T> {
        self.prompted.set(true);
        Err(ErrorCode::ConversationError)
    }

    fn message(&self, kind: MessageKind, text: &OsStr) {
        let count = self.messages.get().saturating_add(1);
        self.messages.set(count);
        if count <= helper::MAX_MESSAGES {
            (self.report)(kind, &text.to_string_lossy());
        }
    }
}

impl<R: Fn(MessageKind, &str), A: Fn(bool, &str) -> Option<Secret>> ConversationAdapter
    for Conversation<'_, R, A>
{
    fn prompt(&self, request: impl AsRef<OsStr>) -> PamResult<OsString> {
        self.question(true, request.as_ref())
    }

    fn masked_prompt(&self, request: impl AsRef<OsStr>) -> PamResult<OsString> {
        self.question(false, request.as_ref())
    }

    fn radio_prompt(&self, _request: impl AsRef<OsStr>) -> PamResult<OsString> {
        self.refuse()
    }

    fn binary_prompt(&self, _data_and_type: (&[u8], u8)) -> PamResult<BinaryData> {
        self.refuse()
    }

    fn error_msg(&self, message: impl AsRef<OsStr>) {
        self.message(MessageKind::Error, message.as_ref());
    }

    fn info_msg(&self, message: impl AsRef<OsStr>) {
        self.message(MessageKind::Info, message.as_ref());
    }
}

/// How a method's result reads: only an untroubled success is an acceptance.
fn method_end(result: PamResult<()>, prompted: bool, flooded: bool) -> MethodEnd {
    if prompted || flooded {
        return MethodEnd::Failed;
    }
    match result {
        Ok(()) => MethodEnd::Authenticated,
        Err(ErrorCode::AuthInfoUnavailable) => MethodEnd::Unavailable,
        Err(
            ErrorCode::AuthenticationError
            | ErrorCode::MaxTries
            | ErrorCode::PermissionDenied
            | ErrorCode::UserUnknown
            | ErrorCode::CredentialsInsufficient,
        ) => MethodEnd::Refused,
        Err(_) => MethodEnd::Failed,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn an_end_is_an_acceptance_only_without_trouble() {
        assert_eq!(method_end(Ok(()), false, false), MethodEnd::Authenticated);
        assert_eq!(method_end(Ok(()), true, false), MethodEnd::Failed);
        assert_eq!(method_end(Ok(()), false, true), MethodEnd::Failed);
        for refusal in [
            ErrorCode::AuthenticationError,
            ErrorCode::MaxTries,
            ErrorCode::UserUnknown,
            ErrorCode::PermissionDenied,
            ErrorCode::CredentialsInsufficient,
        ] {
            assert_eq!(method_end(Err(refusal), false, false), MethodEnd::Refused);
        }
        assert_eq!(
            method_end(Err(ErrorCode::AuthInfoUnavailable), false, false),
            MethodEnd::Unavailable
        );
        for broken in [ErrorCode::ConversationError, ErrorCode::ServiceError] {
            assert_eq!(method_end(Err(broken), false, false), MethodEnd::Failed);
        }
        assert_eq!(
            method_end(Err(ErrorCode::AuthenticationError), true, false),
            MethodEnd::Failed,
            "a refusal after an unanswered question is no refusal"
        );
    }

    #[test]
    fn a_passive_method_answers_every_prompt_style_with_an_error() {
        let heard = RefCell::new(Vec::new());
        let report = |kind, text: &str| heard.borrow_mut().push((kind, text.to_owned()));
        let ask = |_: bool, _: &str| Some(Secret::from("never"));
        let prompted = Cell::new(false);
        let messages = Cell::new(0);
        let passive = Conversation {
            passive: true,
            report: &report,
            ask: &ask,
            prompted: &prompted,
            messages: &messages,
        };
        passive.info_msg("Place your finger");
        passive.error_msg("No match");
        assert!(!prompted.get());
        assert_eq!(passive.prompt("login: "), Err(ErrorCode::ConversationError));
        assert!(prompted.replace(false));
        assert_eq!(
            passive.masked_prompt("Password: "),
            Err(ErrorCode::ConversationError)
        );
        assert!(prompted.replace(false));
        assert_eq!(
            passive.radio_prompt("Choose: "),
            Err(ErrorCode::ConversationError)
        );
        assert!(prompted.replace(false));
        assert!(passive.binary_prompt((b"x", 0)).is_err());
        assert!(prompted.get());
        assert_eq!(
            *heard.borrow(),
            [
                (MessageKind::Info, "Place your finger".to_owned()),
                (MessageKind::Error, "No match".to_owned())
            ]
        );
    }

    #[test]
    fn a_typed_method_asks_hidden_and_visible_questions_and_fails_the_styles_it_cannot_ask() {
        let asked = RefCell::new(Vec::new());
        let report = |_: MessageKind, _: &str| {};
        let ask = |echo: bool, label: &str| {
            asked.borrow_mut().push((echo, label.to_owned()));
            (label != "nothing").then(|| Secret::from("answer"))
        };
        let prompted = Cell::new(false);
        let messages = Cell::new(0);
        let typed = Conversation {
            passive: false,
            report: &report,
            ask: &ask,
            prompted: &prompted,
            messages: &messages,
        };
        assert_eq!(
            typed.masked_prompt("Password: "),
            Ok(OsString::from("answer"))
        );
        assert_eq!(typed.prompt("login: "), Ok(OsString::from("answer")));
        assert_eq!(
            typed.masked_prompt("nothing"),
            Err(ErrorCode::ConversationError),
            "no answer fails the conversation"
        );
        assert!(!prompted.get());
        assert_eq!(
            *asked.borrow(),
            [
                (false, "Password: ".to_owned()),
                (true, "login: ".to_owned()),
                (false, "nothing".to_owned())
            ]
        );
        assert!(typed.radio_prompt("pick").is_err());
        assert!(prompted.get(), "a style the helper can't ask is a failure");
    }

    #[test]
    fn messages_past_the_limit_are_counted_and_not_reported() {
        let heard = Cell::new(0);
        let report = |_: MessageKind, _: &str| heard.update(|n| n + 1);
        let ask = |_: bool, _: &str| None;
        let prompted = Cell::new(false);
        let messages = Cell::new(0);
        let conversation = Conversation {
            passive: true,
            report: &report,
            ask: &ask,
            prompted: &prompted,
            messages: &messages,
        };
        for _ in 0..helper::MAX_MESSAGES + 5 {
            conversation.info_msg("again");
        }
        assert_eq!(heard.get(), helper::MAX_MESSAGES);
        assert_eq!(messages.get(), helper::MAX_MESSAGES + 5);
    }
}
