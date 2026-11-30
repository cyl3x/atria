//! The contract between the service and `atria-lock-auth`, the helper process that asks PAM:
//! its name, its arguments, its exit codes, the lines it prints, and the user it checks. The
//! helper's own code is atria-lock-pam, which only that binary links, so the shell never loads
//! PAM's modules.
//!
//! One helper runs one method: `atria-lock-auth --method [--passive] SERVICE`. PAM's messages
//! leave as `info TEXT` and `error TEXT` lines on standard output and its questions as
//! `prompt hidden TEXT` and `prompt visible TEXT`; an answer is one line on standard input. A
//! passive helper fails every question at once. The exit code is the verdict ([`MethodEnd`]).

use nix::unistd::{Uid, User};
use rustix::process::getuid;

use crate::state::MessageKind;

/// The helper's program name; it sits beside the shell's own binary.
pub const PROGRAM: &str = "atria-lock-auth";

/// The option that selects the method mode, the only one the helper has.
pub const METHOD: &str = "--method";

/// The method mode's flag for a conversation that takes no typed text.
pub const PASSIVE: &str = "--passive";

/// The exit code for a stack that accepted.
pub const AUTHENTICATED: u8 = 0;

/// The exit code for a stack that refused: a wrong answer, a locked account, a user PAM doesn't
/// know.
pub const REFUSED: u8 = 1;

/// The exit code for a method that couldn't be run: PAM broke, a passive method was asked a
/// question, the arguments or an answer were wrong, or the parent was gone.
pub const FAILED: u8 = 2;

/// The exit code for a stack that can't check now: no reader, nothing enrolled, the device in use.
pub const UNAVAILABLE: u8 = 3;

/// The longest message text passed on, in characters.
pub const MAX_MESSAGE_CHARS: usize = 200;

/// The most messages one conversation may send before it is ended as a failure.
pub const MAX_MESSAGES: usize = 100;

/// How a method's conversation ended, as the helper's exit code says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodEnd {
    /// The administrator's stack accepted: the only end that unlocks.
    Authenticated,
    /// The stack refused (a wrong password, a finger that didn't match).
    Refused,
    /// PAM broke, or a passive method was asked a question.
    Failed,
    /// The stack can't check now.
    Unavailable,
}

impl MethodEnd {
    /// The exit code the helper ends with.
    #[must_use]
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Authenticated => AUTHENTICATED,
            Self::Refused => REFUSED,
            Self::Failed => FAILED,
            Self::Unavailable => UNAVAILABLE,
        }
    }

    /// What a helper's end means: `code` is its exit code, `None` when a signal ended it. Only an
    /// exit with the code 0 is an acceptance; a crash, a kill and a code nobody defined are
    /// [`Failed`](Self::Failed).
    #[must_use]
    pub fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(code) if code == i32::from(AUTHENTICATED) => Self::Authenticated,
            Some(code) if code == i32::from(REFUSED) => Self::Refused,
            Some(code) if code == i32::from(UNAVAILABLE) => Self::Unavailable,
            _ => Self::Failed,
        }
    }
}

/// One line of the helper's standard output for a message: the kind's tag, a space and the text,
/// made one line of at most [`MAX_MESSAGE_CHARS`] characters with control characters as spaces.
#[must_use]
pub fn message_line(kind: MessageKind, text: &str) -> String {
    let tag = match kind {
        MessageKind::Info => "info",
        MessageKind::Error => "error",
    };
    format!("{tag} {}", sanitize(text))
}

/// One line of the helper's standard output for a question PAM asks.
#[must_use]
pub fn prompt_line(echo: bool, text: &str) -> String {
    let style = if echo { "visible" } else { "hidden" };
    format!("prompt {style} {}", sanitize(text))
}

/// The message in a line of the helper's standard output, sanitized again; `None` for anything
/// else (a module's stray output) and for a message without text.
#[must_use]
pub fn parse_message_line(line: &str) -> Option<(MessageKind, String)> {
    let (kind, text) = line
        .strip_prefix("info ")
        .map(|text| (MessageKind::Info, text))
        .or_else(|| {
            line.strip_prefix("error ")
                .map(|text| (MessageKind::Error, text))
        })?;
    let text = sanitize(text);
    (!text.trim().is_empty()).then_some((kind, text))
}

/// The question in a line of the helper's standard output: whether the answer is echoed, and the
/// label; `None` for any other line.
#[must_use]
pub fn parse_prompt_line(line: &str) -> Option<(bool, String)> {
    let (echo, text) = line
        .strip_prefix("prompt hidden ")
        .map(|text| (false, text))
        .or_else(|| {
            line.strip_prefix("prompt visible ")
                .map(|text| (true, text))
        })?;
    Some((echo, sanitize(text)))
}

/// Characters that reorder or break lines without being control characters: the bidirectional
/// controls and the line and paragraph separators. A message shows as the module wrote it, and a
/// mark in it must not rearrange what is around it.
fn hides_text(character: char) -> bool {
    matches!(
        character,
        '\u{2028}' | '\u{2029}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn sanitize(text: &str) -> String {
    text.chars()
        .filter(|character| !hides_text(*character))
        .take(MAX_MESSAGE_CHARS)
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// The login name of the user this process runs as, found by uid through the name service.
///
/// # Errors
///
/// When the uid has no entry or the lookup fails: the name `$USER` would give isn't trusted to pick
/// whose password unlocks the session.
pub fn current_user() -> Result<String, String> {
    let uid = getuid().as_raw();
    user_named(User::from_uid(Uid::from_raw(uid)), uid)
}

fn user_named(found: nix::Result<Option<User>>, uid: u32) -> Result<String, String> {
    match found {
        Ok(Some(user)) if !user.name.is_empty() => Ok(user.name),
        Ok(_) => Err(format!("no user with uid {uid}")),
        Err(error) => Err(format!("looking up uid {uid}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str) -> User {
        User {
            name: name.to_owned(),
            passwd: std::ffi::CString::default(),
            uid: Uid::from_raw(1000),
            gid: nix::unistd::Gid::from_raw(100),
            gecos: std::ffi::CString::default(),
            dir: "/".into(),
            shell: "/bin/sh".into(),
        }
    }

    #[test]
    fn a_user_the_name_service_knows_is_named() {
        assert_eq!(
            user_named(Ok(Some(user("alice"))), 1000),
            Ok("alice".to_owned())
        );
    }

    #[test]
    fn a_uid_without_an_entry_or_a_failed_lookup_is_an_error() {
        assert!(user_named(Ok(None), 1000).is_err());
        assert!(user_named(Ok(Some(user(""))), 1000).is_err());
        assert!(user_named(Err(nix::errno::Errno::EIO), 1000).is_err());
    }

    #[test]
    fn the_current_user_is_the_one_the_name_service_gives_for_the_uid() {
        let expected = User::from_uid(Uid::from_raw(getuid().as_raw()));
        if let Ok(Some(expected)) = expected {
            assert_eq!(current_user(), Ok(expected.name));
        }
    }

    #[test]
    fn an_end_survives_the_trip_through_an_exit_code() {
        for end in [
            MethodEnd::Authenticated,
            MethodEnd::Refused,
            MethodEnd::Failed,
            MethodEnd::Unavailable,
        ] {
            assert_eq!(MethodEnd::from_code(Some(i32::from(end.exit_code()))), end);
        }
    }

    #[test]
    fn only_the_zero_code_is_an_acceptance() {
        // a panic, a shell's "not found", a code nobody defined, and a signal (no code)
        for other in [Some(4), Some(101), Some(127), Some(-1), Some(256), None] {
            assert_eq!(MethodEnd::from_code(other), MethodEnd::Failed, "{other:?}");
        }
        assert_eq!(MethodEnd::from_code(Some(0)), MethodEnd::Authenticated);
    }

    #[test]
    fn a_message_is_one_short_line_of_text() {
        let line = message_line(MessageKind::Error, "a\nb\x1b[31m\tc");
        assert_eq!(line, "error a b [31m c");
        assert!(!line.contains('\n'));
        let long = message_line(MessageKind::Info, &"x".repeat(1000));
        assert_eq!(long.len(), "info ".len() + MAX_MESSAGE_CHARS);
    }

    #[test]
    fn line_separators_and_bidirectional_controls_are_dropped() {
        let line = message_line(
            MessageKind::Info,
            "a\u{2028}b\u{2029}c\u{202E}d\u{2066}e\u{200F}f",
        );
        assert_eq!(line, "info abcdef");
        assert_eq!(
            parse_message_line("info x\u{202E}y"),
            Some((MessageKind::Info, "xy".to_owned()))
        );
    }

    #[test]
    fn a_message_line_parses_back_and_stray_output_does_not() {
        for kind in [MessageKind::Info, MessageKind::Error] {
            let line = message_line(kind, "Place your finger");
            assert_eq!(
                parse_message_line(&line),
                Some((kind, "Place your finger".to_owned()))
            );
        }
        assert_eq!(parse_message_line("debug something"), None);
        assert_eq!(parse_message_line("info "), None);
        assert_eq!(parse_message_line("info"), None);
        assert_eq!(
            parse_message_line("info a\u{7}b"),
            Some((MessageKind::Info, "a b".to_owned()))
        );
    }

    #[test]
    fn a_prompt_line_parses_back_with_its_echo_and_other_lines_are_not_prompts() {
        for echo in [true, false] {
            assert_eq!(
                parse_prompt_line(&prompt_line(echo, "Code: ")),
                Some((echo, "Code: ".to_owned()))
            );
        }
        assert_eq!(parse_prompt_line("info Code: "), None);
        assert_eq!(parse_prompt_line("prompt secret x"), None);
        assert_eq!(parse_message_line(&prompt_line(false, "Password: ")), None);
    }
}
