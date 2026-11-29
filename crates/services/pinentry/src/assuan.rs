//! gpg-agent's side of the Assuan pinentry protocol, without any I/O: lines in, lines out.
//!
//! [`Session`] is what a pinentry program is to gpg-agent: it collects `SET…` and `OPTION`
//! commands, answers `GETINFO`, and turns `GETPIN`, `CONFIRM` and `MESSAGE` into an [`Ask`] for
//! whoever shows it, then the [`Outcome`] back into the lines gpg-agent expects. The error codes
//! are libgpg-error's, with source `pinentry` (5) for what the user decided and `user 1` (32) for
//! what the protocol itself refused, as pinentry's own programs report them.

use atria_core::{MAX_NAME_CHARS, MAX_TEXT_CHARS, bounded_line};
use zeroize::Zeroizing;

use crate::request::{Ask, Mode, Secret};

/// `GPG_ERR_CANCELED` from the pinentry source: the user cancelled.
const CANCELLED: u32 = 83_886_179;
/// `GPG_ERR_TIMEOUT` from the pinentry source.
const TIMED_OUT: u32 = 83_886_142;
/// `GPG_ERR_NOT_CONFIRMED` from the pinentry source: the third button.
const NOT_CONFIRMED: u32 = 83_886_194;
/// `GPG_ERR_ASS_UNKNOWN_CMD` from the user source.
const UNKNOWN_COMMAND: u32 = 536_871_187;
/// `GPG_ERR_ASS_PARAMETER` from the user source.
const BAD_PARAMETER: u32 = 536_871_192;
/// `GPG_ERR_ASS_LINE_TOO_LONG` from the user source.
const LINE_TOO_LONG: u32 = 536_871_175;

/// `GPG_ERR_ASS_SYNTAX` from the user source.
const SYNTAX: u32 = 536_871_188;

/// Assuan's longest line without its line break: libassuan's buffer is 1002 bytes, which holds
/// this and a carriage return and line feed.
pub(crate) const MAX_LINE: usize = 1000;
/// How much of a `D` line's data one line carries: room for `D `, and for an escape that the cut
/// must not split.
const DATA_PER_LINE: usize = 900;
/// How much of a passphrase gpg-agent is asked to rate: pinentry cuts it at 300 bytes.
const QUALITY_BYTES: usize = 300;
/// What `SETQUALITYBAR` without a text shows.
const DEFAULT_QUALITY_LABEL: &str = "Quality:";
/// What `SETREPEAT` without a text shows.
const DEFAULT_REPEAT_LABEL: &str = "Repeat:";

/// How a request ended, as the pinentry program learned it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The passphrase; `repeated` when a second field matched it.
    Pin {
        /// What was typed.
        pin: Secret,
        /// Whether a repeat field was asked and matched.
        repeated: bool,
    },
    /// OK was chosen.
    Confirmed,
    /// The third button was chosen.
    NotConfirmed,
    /// The user cancelled.
    Cancelled,
    /// No answer came within the request's timeout.
    TimedOut,
    /// Nobody could be asked, for the reason given (it goes into the error text).
    Refused(String),
}

/// The labels gpg-agent translates, which a request's own `SET…` overrides.
#[derive(Debug, Default)]
struct Labels {
    ok: String,
    cancel: String,
    prompt: String,
}

/// What [`Session::feed`] wants done with a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Send these lines.
    Reply(Vec<String>),
    /// Ask the user, then call [`Session::finish`] with how it ended.
    Ask(Box<Ask>),
    /// Send these lines and end the session.
    Bye(Vec<String>),
}

/// One gpg-agent connection's state.
#[derive(Debug)]
pub(crate) struct Session {
    pid: u32,
    owner: (u32, u32),
    display: String,
    settings: Ask,
    /// gpg-agent's `default-*` labels in the user's language: sent once per connection, so
    /// `RESET` keeps them
    defaults: Labels,
    /// The client process gpg-agent named in `OPTION owner=`: sent once per connection, so
    /// `RESET` keeps it
    client: Option<u32>,
    /// `OPTION allow-external-password-cache`: sent once per connection, so `RESET` keeps it
    external_cache: bool,
    asking: Option<Mode>,
}

impl Session {
    /// A session for the process `pid` running as user and group `owner`; they answer
    /// `GETINFO pid` and `ttyinfo`.
    pub(crate) fn new(pid: u32, owner: (u32, u32)) -> Self {
        Self {
            pid,
            owner,
            display: String::new(),
            settings: Ask::default(),
            defaults: Labels::default(),
            client: None,
            external_cache: false,
            asking: None,
        }
    }

    /// The line a server says first.
    pub(crate) fn greeting() -> String {
        "OK Pleased to meet you".to_owned()
    }

    /// Handles one line gpg-agent sent, without its line break.
    pub(crate) fn feed(&mut self, line: &str) -> Step {
        let line = line.trim_end_matches('\r');
        if line.len() > MAX_LINE {
            return Step::Reply(vec![error(LINE_TOO_LONG, "Line too long")]);
        }
        if line.starts_with(' ') {
            return Step::Reply(vec![error(SYNTAX, "Syntax error")]);
        }
        let (command, parameters) = match line.split_once(' ') {
            Some((command, parameters)) => (command, parameters.trim_start()),
            None => (line, ""),
        };
        // libassuan falls back to a case-insensitive match
        let command = command.to_ascii_uppercase();
        let command = command.as_str();
        match command {
            "" => Step::Reply(Vec::new()),
            comment if comment.starts_with('#') => Step::Reply(Vec::new()),
            "NOP" | "CLEARPASSPHRASE" => ok(),
            "HELP" => Step::Reply(vec![
                "# GETPIN CONFIRM MESSAGE SET… OPTION GETINFO".into(),
                "OK".into(),
            ]),
            "BYE" => Step::Bye(vec!["OK closing connection".into()]),
            "RESET" => {
                self.settings = Ask::default();
                ok()
            }
            "OPTION" => self.option(parameters),
            "GETINFO" => self.info(parameters),
            "GETPIN" => self.ask(Mode::Pin),
            "MESSAGE" => self.ask(Mode::Message),
            "CONFIRM" => {
                let one_button = parameters
                    .split_whitespace()
                    .any(|word| word == "--one-button");
                self.ask(if one_button {
                    Mode::Message
                } else {
                    Mode::Confirm
                })
            }
            _ => self.set(command, parameters),
        }
    }

    /// The lines that end the request [`Step::Ask`] started. They are wiped when dropped: those of
    /// [`Outcome::Pin`] carry the passphrase.
    pub(crate) fn finish(&mut self, outcome: Outcome) -> Vec<Zeroizing<String>> {
        let one_button = self.asking.take() == Some(Mode::Message);
        match outcome {
            Outcome::Pin { pin, repeated } => {
                let mut lines = Vec::new();
                if repeated {
                    lines.push(Zeroizing::new("S PIN_REPEATED".to_owned()));
                }
                lines.extend(data_lines(pin.expose()));
                lines.push(Zeroizing::new("OK".to_owned()));
                lines
            }
            Outcome::Confirmed => vec![Zeroizing::new("OK".to_owned())],
            // pinentry answers OK to a message that was closed instead of confirmed
            Outcome::Cancelled if one_button => vec![Zeroizing::new("OK".to_owned())],
            Outcome::NotConfirmed => vec![Zeroizing::new(error(NOT_CONFIRMED, "Not confirmed"))],
            Outcome::Cancelled => vec![Zeroizing::new(error(CANCELLED, "Operation cancelled"))],
            Outcome::TimedOut => vec![Zeroizing::new(error(TIMED_OUT, "Timeout"))],
            Outcome::Refused(reason) => vec![Zeroizing::new(error(
                CANCELLED,
                &format!("Operation cancelled: {reason}"),
            ))],
        }
    }

    fn ask(&mut self, mode: Mode) -> Step {
        let mut ask = std::mem::take(&mut self.settings);
        ask.mode = Some(mode);
        ask.owner = self.client;
        let keyinfo = ask.cache_key.clone();
        // the keyinfo is the request's own, but it is only a cache key where gpg-agent allows one
        ask.cache_key = ask
            .cache_key
            .take()
            .filter(|_| self.external_cache && mode == Mode::Pin);
        // what gpg-agent says again with every request; a stale error would show on the next one
        self.settings = Ask {
            error: String::new(),
            mode: None,
            cache_key: keyinfo,
            ..ask.clone()
        };
        if mode != Mode::Pin {
            ask.repeat = None;
            ask.quality_bar = None;
        }
        if mode == Mode::Message {
            ask.not_ok = None;
        }
        for (label, default) in [
            (&mut ask.ok, &self.defaults.ok),
            (&mut ask.cancel, &self.defaults.cancel),
            (&mut ask.prompt, &self.defaults.prompt),
        ] {
            if label.is_empty() {
                label.clone_from(default);
            }
        }
        self.asking = Some(mode);
        Step::Ask(Box::new(bounded(ask)))
    }

    fn option(&mut self, parameters: &str) -> Step {
        // every option is accepted: the ones that matter to a window we don't draw (grab,
        // touch-file) change nothing here
        let (name, value) = parameters.split_once('=').unwrap_or((parameters, ""));
        let value = value.trim();
        match name.trim() {
            "display" => value.clone_into(&mut self.display),
            "default-ok" => self.defaults.ok = without_mnemonic(value),
            "default-cancel" => self.defaults.cancel = without_mnemonic(value),
            "default-prompt" => value.clone_into(&mut self.defaults.prompt),
            "allow-external-password-cache" => self.external_cache = true,
            // `PID/UID host`: the process is the one that asked gpg-agent
            "owner" => {
                self.client = value
                    .split(['/', ' '])
                    .next()
                    .and_then(|pid| pid.parse().ok());
            }
            _ => {}
        }
        ok()
    }

    fn info(&self, what: &str) -> Step {
        let value = match what.trim() {
            "pid" => self.pid.to_string(),
            "version" => env!("CARGO_PKG_VERSION").to_owned(),
            "flavor" => "atria".to_owned(),
            "ttyinfo" => {
                let display = if self.display.is_empty() {
                    "-"
                } else {
                    &self.display
                };
                format!("- - {display} - {}/{} -", self.owner.0, self.owner.1)
            }
            _ => return Step::Reply(vec![error(BAD_PARAMETER, "Invalid parameter")]),
        };
        Step::Reply(vec![format!("D {}", escape_data(&value)), "OK".into()])
    }

    fn set(&mut self, command: &str, parameters: &str) -> Step {
        let text = unescape(parameters);
        let settings = &mut self.settings;
        match command {
            "SETTITLE" => settings.title = text,
            "SETDESC" => settings.description = text,
            "SETPROMPT" => settings.prompt = text,
            "SETERROR" => settings.error = text,
            "SETOK" => settings.ok = without_mnemonic(&text),
            "SETCANCEL" => settings.cancel = without_mnemonic(&text),
            "SETNOTOK" => settings.not_ok = Some(without_mnemonic(&text)),
            "SETREPEAT" => settings.repeat = Some(or(text, DEFAULT_REPEAT_LABEL)),
            "SETREPEATERROR" => settings.repeat_error = text,
            "SETQUALITYBAR" => {
                settings.quality_bar = Some(or(without_mnemonic(&text), DEFAULT_QUALITY_LABEL));
            }
            "SETTIMEOUT" => {
                if text.is_empty() {
                    settings.timeout = 0;
                } else if let Ok(seconds) = text.trim().parse() {
                    settings.timeout = seconds;
                } else {
                    return Step::Reply(vec![error(BAD_PARAMETER, "Invalid parameter")]);
                }
            }
            // accepted and unused: the tooltip texts and generated passphrases are the config's
            // business, or nobody's
            "SETKEYINFO" => settings.cache_key = keyinfo(&text),
            "SETREPEATOK" | "SETQUALITYBAR_TT" | "SETGENPIN" | "SETGENPIN_TT" => {}
            _ => return Step::Reply(vec![error(UNKNOWN_COMMAND, "Unknown IPC command")]),
        }
        ok()
    }
}

/// The line gpg-agent gets to ask how good `pin` is: it answers with `D` lines and `END`. The
/// line's buffer is reserved for the longest line, so it never moves while it holds the passphrase.
pub(crate) fn quality_inquiry(pin: &Secret) -> Zeroizing<String> {
    const COMMAND: &str = "INQUIRE QUALITY ";
    let mut line = Zeroizing::new(String::with_capacity(COMMAND.len() + 3 * QUALITY_BYTES));
    line.push_str(COMMAND);
    escape_inquiry(&mut line, truncated(pin.expose()));
    line
}

/// `text` cut to [`QUALITY_BYTES`] at a character boundary, as pinentry does before it asks.
fn truncated(text: &str) -> &str {
    let mut end = text.len().min(QUALITY_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

/// The score in gpg-agent's answer to [`quality_inquiry`], from its lines (`D` lines up to the
/// `END`); `None` when it isn't a number.
pub(crate) fn quality_score<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<i32> {
    let data: String = lines
        .into_iter()
        .filter_map(|line| line.strip_prefix("D "))
        .map(unescape)
        .collect();
    data.trim()
        .parse::<i32>()
        .ok()
        .map(|score| score.clamp(-100, 100))
}

fn ok() -> Step {
    Step::Reply(vec!["OK".into()])
}

fn error(code: u32, text: &str) -> String {
    format!("ERR {code} {text} <Pinentry>")
}

/// A button label without the `_` that marks its accelerator letter (`_OK`); `__` is a literal one.
fn without_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut characters = label.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '_' {
            if characters.peek() == Some(&'_') {
                characters.next();
                out.push('_');
            }
        } else {
            out.push(character);
        }
    }
    out
}

/// `ask` with every text cut to what a dialog shows, without control or bidi characters: gpg-agent
/// sets them, and so does any process that connects to the socket.
fn bounded(mut ask: Ask) -> Ask {
    let line = |text: &mut String| *text = bounded_line(std::mem::take(text), MAX_NAME_CHARS);
    let label = |text: &mut Option<String>| text.iter_mut().for_each(line);
    line(&mut ask.title);
    line(&mut ask.prompt);
    line(&mut ask.error);
    line(&mut ask.ok);
    line(&mut ask.cancel);
    line(&mut ask.repeat_error);
    label(&mut ask.not_ok);
    label(&mut ask.repeat);
    label(&mut ask.quality_bar);
    ask.description = atria_core::bounded(ask.description, MAX_TEXT_CHARS);
    ask
}

/// The longest keyinfo kept: gpg-agent's is a type letter, a slash and a 40-digit keygrip.
const MAX_KEYINFO: usize = 128;

/// What `SETKEYINFO` sets: `None` for `--clear`, an empty text and one that is no keygrip's size.
fn keyinfo(text: &str) -> Option<String> {
    let text = text.trim();
    (text != "--clear" && !text.is_empty() && text.len() <= MAX_KEYINFO).then(|| text.to_owned())
}

fn or(text: String, default: &str) -> String {
    if text.is_empty() {
        default.to_owned()
    } else {
        text
    }
}

/// Decodes `%XX`; a `%` that isn't followed by two hex digits stays as it is. `+` stays: only
/// gpg-agent's `INQUIRE` lines use it for a space.
pub(crate) fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let decoded = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        if let Some(decoded) = decoded {
            out.push(decoded);
            at += 3;
        } else {
            out.push(byte);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// How `character` is written on a `D` line: `%`, carriage return and line feed escaped, as Assuan
/// has it. `utf8` is room for the character's own bytes.
fn data_piece(character: char, utf8: &mut [u8; 4]) -> &str {
    match character {
        '%' => "%25",
        '\r' => "%0D",
        '\n' => "%0A",
        other => other.encode_utf8(utf8),
    }
}

/// What a `D` line carries: `text` with the characters Assuan escapes.
fn escape_data(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut utf8 = [0; 4];
    for character in text.chars() {
        out.push_str(data_piece(character, &mut utf8));
    }
    out
}

/// Appends what an `INQUIRE` line carries: control characters, `%` and `+` escaped, a space as `+`.
fn escape_inquiry(out: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            ' ' => out.push('+'),
            '%' | '+' => push_escaped(out, character),
            control if control < ' ' => push_escaped(out, control),
            other => out.push(other),
        }
    }
}

/// `%` and the two hex digits of an ASCII `character`.
fn push_escaped(out: &mut String, character: char) {
    let code = u32::from(character);
    out.push('%');
    for digit in [(code >> 4) & 0xF, code & 0xF] {
        out.extend(char::from_digit(digit, 16).map(|digit| digit.to_ascii_uppercase()));
    }
}

/// `text` as `D` lines: Assuan's lines are short, and consecutive `D` lines are one value. Each
/// line's buffer is reserved for the longest line and filled one escape at a time, so no copy of
/// `text` is left behind unwiped.
fn data_lines(text: &str) -> Vec<Zeroizing<String>> {
    const PREFIX: &str = "D ";
    let new_line = || {
        let mut line = Zeroizing::new(String::with_capacity(MAX_LINE));
        line.push_str(PREFIX);
        line
    };
    let mut lines = Vec::new();
    let mut line = new_line();
    for character in text.chars() {
        let mut utf8 = [0; 4];
        let piece = data_piece(character, &mut utf8);
        // an escape is whole on one line: a cut inside it would be read as another character
        if line.len() - PREFIX.len() + piece.len() > DATA_PER_LINE {
            lines.push(std::mem::replace(&mut line, new_line()));
        }
        line.push_str(piece);
    }
    lines.push(line);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_d_line_and_data_lines_escape_the_same_characters() {
        let text = "a%b\rc\nd é";
        let lines = data_lines(text);
        let joined: String = lines
            .iter()
            .map(|line| line.trim_start_matches("D "))
            .collect();
        assert_eq!(joined, escape_data(text));
        assert_eq!(joined, "a%25b%0Dc%0Ad é");
    }

    #[test]
    fn data_lines_split_at_the_data_limit_and_keep_every_escape_whole() {
        let lines = |text: &str| -> Vec<usize> {
            data_lines(text).iter().map(|line| line.len() - 2).collect()
        };
        assert_eq!(lines(&"a".repeat(DATA_PER_LINE)), [DATA_PER_LINE]);
        assert_eq!(lines(&"a".repeat(DATA_PER_LINE + 1)), [DATA_PER_LINE, 1]);
        // an escape of three bytes that would pass the limit starts the next line
        let text = format!("{}%", "a".repeat(DATA_PER_LINE - 2));
        assert_eq!(lines(&text), [DATA_PER_LINE - 2, 3]);
        let long = "a".repeat(5 * DATA_PER_LINE);
        let joined: String = data_lines(&long)
            .iter()
            .map(|line| line.trim_start_matches("D ").to_owned())
            .collect();
        assert_eq!(joined, long);
        assert!(data_lines(&long).iter().all(|line| line.len() <= MAX_LINE));
    }

    fn session() -> Session {
        Session::new(4242, (1000, 100))
    }

    fn reply(session: &mut Session, line: &str) -> Vec<String> {
        match session.feed(line) {
            Step::Reply(lines) => lines,
            other => panic!("not a reply: {other:?}"),
        }
    }

    fn ask(session: &mut Session, line: &str) -> Ask {
        match session.feed(line) {
            Step::Ask(ask) => *ask,
            other => panic!("not an ask: {other:?}"),
        }
    }

    #[test]
    fn help_lists_the_commands_and_ends_in_ok() {
        let lines = reply(&mut session(), "HELP");
        assert!(lines.first().is_some_and(|line| line.starts_with("# ")));
        assert_eq!(lines.last().map(String::as_str), Some("OK"));
    }

    #[test]
    fn the_greeting_and_the_blank_lines() {
        assert_eq!(Session::greeting(), "OK Pleased to meet you");
        let mut session = session();
        assert_eq!(reply(&mut session, ""), Vec::<String>::new());
        assert_eq!(reply(&mut session, "# a comment"), Vec::<String>::new());
        assert_eq!(reply(&mut session, "NOP"), ["OK"]);
    }

    #[test]
    fn every_setter_lands_in_the_ask() {
        let mut session = session();
        for line in [
            "SETTITLE Unlock",
            "SETDESC Enter+the passphrase%0Afor key %25ABC",
            "SETPROMPT Passphrase:",
            "SETERROR Bad Passphrase (try 2 of 3)",
            "SETOK _OK",
            "SETCANCEL _Cancel",
            "SETNOTOK _Forget",
            "SETREPEAT Repeat:",
            "SETREPEATERROR does not match",
            "SETQUALITYBAR _Quality:",
            "SETTIMEOUT 30",
        ] {
            assert_eq!(reply(&mut session, line), ["OK"], "{line}");
        }
        let ask = ask(&mut session, "GETPIN");
        assert_eq!(ask.mode, Some(Mode::Pin));
        assert_eq!(ask.title, "Unlock");
        // `+` stays: only gpg-agent's INQUIRE lines decode it
        assert_eq!(ask.description, "Enter+the passphrase\nfor key %ABC");
        assert_eq!(ask.prompt, "Passphrase:");
        assert_eq!(ask.error, "Bad Passphrase (try 2 of 3)");
        // the accelerator marker is for a toolkit's buttons: the config shows plain text
        assert_eq!((ask.ok.as_str(), ask.cancel.as_str()), ("OK", "Cancel"));
        assert_eq!(ask.not_ok.as_deref(), Some("Forget"));
        assert_eq!(ask.repeat.as_deref(), Some("Repeat:"));
        assert_eq!(ask.repeat_error, "does not match");
        assert_eq!(ask.quality_bar.as_deref(), Some("Quality:"));
        assert_eq!(ask.timeout, 30);
    }

    #[test]
    fn every_text_of_a_request_is_bounded_without_control_and_bidi_characters() {
        let mut session = session();
        reply(&mut session, "SETTITLE Unlock%E2%80%AEgpj%0Aline");
        reply(&mut session, "SETDESC Key%E2%80%AE%0Afor+you");
        reply(&mut session, "SETPROMPT Pass%0Aphrase:");
        reply(&mut session, &format!("SETERROR {}", "e".repeat(300)));
        reply(&mut session, "SETOK O%E2%80%AEK");
        reply(&mut session, "SETNOTOK No%09pe");
        let ask = ask(&mut session, "GETPIN");
        assert_eq!(ask.title, "Unlockgpj line");
        assert_eq!(
            ask.description, "Key\nfor+you",
            "a description keeps its lines"
        );
        assert_eq!(ask.prompt, "Pass phrase:");
        assert_eq!(ask.error.chars().count(), MAX_NAME_CHARS);
        assert_eq!(ask.ok, "OK");
        assert_eq!(ask.not_ok.as_deref(), Some("No pe"));
    }

    #[test]
    fn the_error_is_for_one_request_and_the_rest_stays() {
        let mut session = session();
        reply(&mut session, "SETERROR wrong");
        reply(&mut session, "SETDESC for the key");
        assert_eq!(ask(&mut session, "GETPIN").error, "wrong");
        session.finish(Outcome::Cancelled);
        let second = ask(&mut session, "GETPIN");
        assert_eq!(second.error, "");
        assert_eq!(second.description, "for the key");
    }

    #[test]
    fn empty_labels_get_pinentrys_defaults() {
        let mut session = session();
        reply(&mut session, "SETREPEAT");
        reply(&mut session, "SETQUALITYBAR");
        reply(&mut session, "SETTIMEOUT");
        let ask = ask(&mut session, "GETPIN");
        assert_eq!(ask.repeat.as_deref(), Some("Repeat:"));
        assert_eq!(ask.quality_bar.as_deref(), Some("Quality:"));
        assert_eq!(ask.timeout, 0);
    }

    #[test]
    fn gpg_agents_translated_labels_fill_what_a_request_leaves_unset() {
        let mut session = session();
        reply(&mut session, "OPTION default-ok=_OK");
        reply(&mut session, "OPTION default-cancel=Abbre_chen");
        reply(&mut session, "OPTION default-prompt=PIN:");
        let ask = ask(&mut session, "GETPIN");
        assert_eq!(ask.ok, "OK");
        assert_eq!(ask.cancel, "Abbrechen");
        assert_eq!(ask.prompt, "PIN:");
    }

    #[test]
    fn a_literal_underscore_in_a_default_label_stays() {
        let mut session = session();
        reply(&mut session, "OPTION default-ok=snake__case");
        assert_eq!(ask(&mut session, "GETPIN").ok, "snake_case");
    }

    #[test]
    fn a_set_command_overrides_a_default() {
        let mut session = session();
        reply(&mut session, "OPTION default-ok=_OK");
        reply(&mut session, "OPTION default-cancel=_Cancel");
        reply(&mut session, "OPTION default-prompt=PIN:");
        reply(&mut session, "SETOK _Unlock");
        reply(&mut session, "SETCANCEL _Never mind");
        reply(&mut session, "SETPROMPT Passphrase:");
        let ask = ask(&mut session, "GETPIN");
        assert_eq!(ask.ok, "Unlock");
        assert_eq!(ask.cancel, "Never mind");
        assert_eq!(ask.prompt, "Passphrase:");
    }

    #[test]
    fn a_reset_between_requests_keeps_the_defaults() {
        let mut session = session();
        reply(&mut session, "OPTION default-ok=_OK");
        reply(&mut session, "SETOK _Unlock");
        assert_eq!(ask(&mut session, "GETPIN").ok, "Unlock");
        reply(&mut session, "RESET");
        assert_eq!(ask(&mut session, "GETPIN").ok, "OK");
    }

    #[test]
    fn the_other_default_options_are_accepted_and_ignored() {
        let mut session = session();
        for option in [
            "default-yes=_Yes",
            "default-no=_No",
            "default-pwmngr=_Save",
            "default-tt-visi=Show",
        ] {
            assert_eq!(reply(&mut session, &format!("OPTION {option}")), ["OK"]);
        }
        assert_eq!(ask(&mut session, "GETPIN").ok, "");
    }

    #[test]
    fn a_bad_timeout_is_a_parameter_error() {
        assert_eq!(
            reply(&mut session(), "SETTIMEOUT soon"),
            ["ERR 536871192 Invalid parameter <Pinentry>"]
        );
    }

    #[test]
    fn modes_drop_what_they_cannot_show() {
        let mut session = session();
        reply(&mut session, "SETREPEAT again");
        reply(&mut session, "SETQUALITYBAR");
        reply(&mut session, "SETNOTOK no");
        let confirm = ask(&mut session, "CONFIRM");
        assert_eq!(confirm.mode, Some(Mode::Confirm));
        assert_eq!((confirm.repeat, confirm.quality_bar), (None, None));
        assert_eq!(confirm.not_ok.as_deref(), Some("no"));
        session.finish(Outcome::Confirmed);
        let one_button = ask(&mut session, "CONFIRM --one-button");
        assert_eq!(one_button.mode, Some(Mode::Message));
        assert_eq!(one_button.not_ok, None);
        session.finish(Outcome::Confirmed);
        assert_eq!(ask(&mut session, "MESSAGE").mode, Some(Mode::Message));
        // the pin request still has what was set for it
        session.finish(Outcome::Confirmed);
        let pin = ask(&mut session, "GETPIN");
        assert_eq!(pin.repeat.as_deref(), Some("again"));
    }

    #[test]
    fn getinfo_answers_what_gpg_agent_asks() {
        let mut session = session();
        assert_eq!(reply(&mut session, "GETINFO pid"), ["D 4242", "OK"]);
        assert_eq!(reply(&mut session, "GETINFO flavor"), ["D atria", "OK"]);
        assert_eq!(
            reply(&mut session, "GETINFO version"),
            [format!("D {}", env!("CARGO_PKG_VERSION")), "OK".to_owned()]
        );
        assert_eq!(
            reply(&mut session, "GETINFO ttyinfo"),
            ["D - - - - 1000/100 -", "OK"]
        );
        reply(&mut session, "OPTION display=:0");
        assert_eq!(
            reply(&mut session, "GETINFO ttyinfo"),
            ["D - - :0 - 1000/100 -", "OK"]
        );
        assert_eq!(
            reply(&mut session, "GETINFO nothing"),
            ["ERR 536871192 Invalid parameter <Pinentry>"]
        );
    }

    #[test]
    fn gpg_agents_owner_option_names_the_process_that_asked() {
        let mut session = Session::new(1, (1000, 1000));
        assert_eq!(ask(&mut session, "GETPIN").owner, None, "no option yet");
        reply(&mut session, "OPTION owner=1234/1000 host");
        assert_eq!(ask(&mut session, "GETPIN").owner, Some(1234));
        reply(&mut session, "RESET");
        assert_eq!(
            ask(&mut session, "GETPIN").owner,
            Some(1234),
            "RESET keeps it"
        );
        reply(&mut session, "OPTION owner=nonsense");
        assert_eq!(ask(&mut session, "GETPIN").owner, None);
    }

    #[test]
    fn the_keyinfo_is_the_cache_key_only_where_gpg_agent_allows_a_cache() {
        let mut session = session();
        reply(&mut session, "SETKEYINFO n/ABCDEF");
        assert_eq!(ask(&mut session, "GETPIN").cache_key, None, "no option yet");
        reply(&mut session, "OPTION allow-external-password-cache");
        reply(&mut session, "SETKEYINFO n/ABCDEF");
        assert_eq!(
            ask(&mut session, "GETPIN").cache_key.as_deref(),
            Some("n/ABCDEF")
        );
        assert_eq!(
            ask(&mut session, "GETPIN").cache_key.as_deref(),
            Some("n/ABCDEF"),
            "gpg-agent sets it again with every request, and until then it stays"
        );
        assert_eq!(ask(&mut session, "CONFIRM").cache_key, None);
        assert_eq!(ask(&mut session, "MESSAGE").cache_key, None);
        assert_eq!(
            ask(&mut session, "GETPIN").cache_key.as_deref(),
            Some("n/ABCDEF"),
            "a confirmation doesn't take it"
        );
    }

    #[test]
    fn no_keyinfo_clear_and_reset_leave_no_cache_key() {
        let mut session = session();
        reply(&mut session, "OPTION allow-external-password-cache");
        for line in ["SETKEYINFO", "SETKEYINFO --clear"] {
            reply(&mut session, "SETKEYINFO n/ABCDEF");
            reply(&mut session, line);
            assert_eq!(ask(&mut session, "GETPIN").cache_key, None, "{line}");
        }
        reply(&mut session, "SETKEYINFO n/ABCDEF");
        reply(&mut session, "RESET");
        assert_eq!(ask(&mut session, "GETPIN").cache_key, None, "RESET");
        reply(&mut session, &format!("SETKEYINFO {}", "k".repeat(300)));
        assert_eq!(ask(&mut session, "GETPIN").cache_key, None, "too long");
        reply(&mut session, "SETKEYINFO s/ABCDEF");
        assert_eq!(
            ask(&mut session, "GETPIN").cache_key.as_deref(),
            Some("s/ABCDEF"),
            "RESET keeps the option"
        );
    }

    #[test]
    fn options_are_accepted_and_unknown_commands_are_not() {
        let mut session = session();
        for line in [
            "OPTION ttyname=/dev/pts/1",
            "OPTION lc-ctype=de_DE.UTF-8",
            "OPTION allow-external-password-cache",
            "OPTION no-such-option=1",
            "SETKEYINFO n/ABCDEF",
            "SETGENPIN Generate",
        ] {
            assert_eq!(reply(&mut session, line), ["OK"], "{line}");
        }
        assert_eq!(
            reply(&mut session, "FROBNICATE now"),
            ["ERR 536871187 Unknown IPC command <Pinentry>"]
        );
        // libassuan matches a command case-insensitively when the exact name isn't known
        assert_eq!(reply(&mut session, "getinfo pid"), ["D 4242", "OK"]);
        assert_eq!(reply(&mut session, "SetDesc Hi"), ["OK"]);
        assert_eq!(ask(&mut session, "getpin").description, "Hi");
        assert_eq!(
            reply(&mut session, "frobnicate"),
            ["ERR 536871187 Unknown IPC command <Pinentry>"]
        );
    }

    #[test]
    fn a_line_that_starts_with_a_space_is_a_syntax_error() {
        for line in [" NOP", " ", "  GETPIN"] {
            assert_eq!(
                reply(&mut session(), line),
                ["ERR 536871188 Syntax error <Pinentry>"],
                "{line:?}"
            );
        }
    }

    #[test]
    fn a_line_of_the_longest_length_is_taken_and_a_longer_one_refused() {
        let longest = format!("SETDESC {}", "x".repeat(MAX_LINE - "SETDESC ".len()));
        assert_eq!(longest.len(), MAX_LINE);
        assert_eq!(reply(&mut session(), &longest), ["OK"]);
        assert_eq!(reply(&mut session(), &format!("{longest}\r")), ["OK"]);
        assert_eq!(
            reply(&mut session(), &format!("{longest}x")),
            ["ERR 536871175 Line too long <Pinentry>"]
        );
    }

    #[test]
    fn reset_forgets_the_settings_and_bye_ends() {
        let mut session = session();
        reply(&mut session, "SETDESC old");
        assert_eq!(reply(&mut session, "RESET"), ["OK"]);
        assert_eq!(ask(&mut session, "GETPIN").description, "");
        assert_eq!(
            session.feed("BYE"),
            Step::Bye(vec!["OK closing connection".into()])
        );
    }

    fn texts(lines: &[Zeroizing<String>]) -> Vec<String> {
        lines.iter().map(|line| String::clone(line)).collect()
    }

    #[test]
    fn a_pin_is_sent_as_escaped_data_after_the_status() {
        let mut session = session();
        ask(&mut session, "GETPIN");
        let lines = session.finish(Outcome::Pin {
            pin: Secret::from("a%b\nc d"),
            repeated: true,
        });
        assert_eq!(texts(&lines), ["S PIN_REPEATED", "D a%25b%0Ac d", "OK"]);
        ask(&mut session, "GETPIN");
        let lines = session.finish(Outcome::Pin {
            pin: Secret::from(String::new()),
            repeated: false,
        });
        assert_eq!(texts(&lines), ["D ", "OK"]);
    }

    #[test]
    fn a_long_pin_is_split_between_characters_and_escapes() {
        let pin = "%".repeat(1000);
        let lines = data_lines(&pin);
        assert!(lines.len() > 1);
        for line in &lines {
            assert!(line.len() <= MAX_LINE);
            assert!(
                line.trim_start_matches("D ").len() % 3 == 0,
                "an escape was cut"
            );
        }
        let joined: String = lines
            .iter()
            .filter_map(|line| line.strip_prefix("D "))
            .collect();
        assert_eq!(unescape(&joined), pin);
        assert!(lines.iter().all(|line| line.capacity() == MAX_LINE));
        let multibyte = "é".repeat(700);
        let joined: String = data_lines(&multibyte)
            .iter()
            .filter_map(|line| line.strip_prefix("D ").map(str::to_owned))
            .collect();
        assert_eq!(joined, multibyte);
    }

    #[test]
    fn every_outcome_has_its_lines() {
        let mut session = session();
        let mut finish = |line: &str, outcome| {
            ask(&mut session, line);
            texts(&session.finish(outcome))
        };
        assert_eq!(finish("CONFIRM", Outcome::Confirmed), ["OK"]);
        assert_eq!(
            finish("CONFIRM", Outcome::NotConfirmed),
            ["ERR 83886194 Not confirmed <Pinentry>"]
        );
        assert_eq!(
            finish("GETPIN", Outcome::Cancelled),
            ["ERR 83886179 Operation cancelled <Pinentry>"]
        );
        assert_eq!(
            finish("GETPIN", Outcome::TimedOut),
            ["ERR 83886142 Timeout <Pinentry>"]
        );
        assert_eq!(
            finish("GETPIN", Outcome::Refused("no window".into())),
            ["ERR 83886179 Operation cancelled: no window <Pinentry>"]
        );
        // a message that was closed was still shown
        assert_eq!(finish("MESSAGE", Outcome::Cancelled), ["OK"]);
        assert_eq!(finish("CONFIRM --one-button", Outcome::Cancelled), ["OK"]);
        assert_eq!(
            finish("MESSAGE", Outcome::TimedOut),
            ["ERR 83886142 Timeout <Pinentry>"]
        );
    }

    #[test]
    fn accelerator_markers_come_off_labels() {
        assert_eq!(without_mnemonic("_OK"), "OK");
        assert_eq!(without_mnemonic("Save _as"), "Save as");
        assert_eq!(without_mnemonic("snake__case"), "snake_case");
        assert_eq!(without_mnemonic("plain"), "plain");
    }

    #[test]
    fn unescaping_leaves_what_is_not_an_escape() {
        assert_eq!(unescape("a%41b"), "aAb");
        assert_eq!(unescape("100%"), "100%");
        assert_eq!(unescape("%zz"), "%zz");
        assert_eq!(unescape("%4"), "%4");
        assert_eq!(unescape("%C3%A9"), "é");
        assert_eq!(unescape("a+b"), "a+b");
    }

    #[test]
    fn the_quality_inquiry_cuts_the_passphrase_between_characters() {
        let line = |pin: &str| String::clone(&quality_inquiry(&Secret::from(pin)));
        let prefix = "INQUIRE QUALITY ";
        assert_eq!(
            line(&"a".repeat(300)),
            format!("{prefix}{}", "a".repeat(300))
        );
        assert_eq!(
            line(&"a".repeat(301)),
            format!("{prefix}{}", "a".repeat(300))
        );
        // 299 bytes and then a two-byte character: it doesn't fit, so it goes whole
        let pin = format!("{}é", "a".repeat(299));
        assert_eq!(line(&pin), format!("{prefix}{}", "a".repeat(299)));
        assert!(
            line(&"\n".repeat(400)).len() < MAX_LINE,
            "escaped, it still fits a line"
        );
    }

    #[test]
    fn the_quality_inquiry_escapes_for_gpg_agent() {
        assert_eq!(
            *quality_inquiry(&Secret::from("a b+c%d\ne")),
            "INQUIRE QUALITY a+b%2Bc%25d%0Ae"
        );
        assert_eq!(quality_score(["D 42"]), Some(42));
        assert_eq!(quality_score(["D -7"]), Some(-7));
        assert_eq!(quality_score(["D 1", "D 2"]), Some(12));
        assert_eq!(quality_score(["D 900"]), Some(100));
        assert_eq!(quality_score(["D x"]), None);
        assert_eq!(quality_score([]), None);
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_line_of_any_text_is_answered_without_panicking(line in "\\PC{0,1100}") {
            let mut session = Session::new(1, (0, 0));
            drop(session.feed(&line));
        }

        #[test]
        fn a_conversation_of_any_lines_never_panics(lines in vec("[A-Za-z# %0-9=_-]{0,60}", 0..20)) {
            let mut session = Session::new(1, (0, 0));
            for line in &lines {
                if let Step::Bye(_) = session.feed(line) {
                    break;
                }
            }
        }

        #[test]
        fn a_line_beyond_the_limit_is_refused(extra in 1_usize..50, filler in "[A-Z ]") {
            let mut session = Session::new(1, (0, 0));
            let line = filler.repeat(MAX_LINE + extra);
            let Step::Reply(lines) = session.feed(&line) else {
                return Err(TestCaseError::fail("not a reply"));
            };
            prop_assert_eq!(lines.len(), 1);
            prop_assert!(lines.iter().all(|line| line.starts_with("ERR ") && line.contains("Line too long")));
        }

        #[test]
        fn unescaping_any_text_never_panics(text in "\\PC{0,80}") {
            drop(unescape(&text));
        }

        #[test]
        fn data_unescapes_to_what_was_escaped(text in "\\PC{0,80}\r?\n?%?") {
            prop_assert_eq!(unescape(&escape_data(&text)), text);
        }

        #[test]
        fn data_lines_are_short_and_carry_the_whole_text(text in "(\\PC|[%\r\n]){0,3000}") {
            let lines = data_lines(&text);
            let mut carried = String::new();
            for line in &lines {
                prop_assert!(line.len() <= MAX_LINE);
                let Some(data) = line.strip_prefix("D ") else {
                    return Err(TestCaseError::fail("not a data line"));
                };
                carried.push_str(&unescape(data));
            }
            prop_assert_eq!(carried, text);
        }

        #[test]
        fn the_quality_score_of_any_lines_never_panics(
            lines in vec(prop_oneof!["D [-+0-9%]{0,6}", "\\PC{0,40}"], 0..6),
        ) {
            let _ = quality_score(lines.iter().map(String::as_str));
        }
    }
}
