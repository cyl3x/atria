//! Polkit's authentication helper: how it's reached, and the line protocol it speaks.
//!
//! The helper does the authentication (PAM, in a setuid or socket-activated process) and tells
//! polkitd itself when it succeeded; this side only relays what PAM asks and what the user
//! answers. The protocol is polkit's own (`polkitagentsession.c`, `polkitagenthelper-pam.c`):
//! the helper writes one escaped line per event, `PAM_PROMPT_ECHO_OFF <text>`,
//! `PAM_PROMPT_ECHO_ON <text>`, `PAM_ERROR_MSG <text>`, `PAM_TEXT_INFO <text>`, and finally
//! `SUCCESS` or `FAILURE`; the agent writes the cookie first, then one line per answer.
//!
//! # Notes
//!
//! - **The helper** (`helper.rs`): polkit's socket-activated helper at
//!   `/run/polkit/agent-helper.socket` where it exists (write the user's name and the cookie, one
//!   line each), else the setuid `polkit-agent-helper-1` (argument: the user; write the cookie on
//!   standard input), then one line per answer. The setuid helper runs with a cleared environment
//!   but `LANG`, `LANGUAGE` and `LC_MESSAGES`, which keep PAM's messages in the user's language. It
//!   writes `PAM_PROMPT_ECHO_OFF <text>`, `PAM_PROMPT_ECHO_ON <text>`, `PAM_ERROR_MSG <text>`,
//!   `PAM_TEXT_INFO <text>`, and `SUCCESS` or `FAILURE`, each escaped with `g_strescape` (backslash
//!   sequences and octal bytes), which the parser undoes. It reports success to polkitd itself. The
//!   setuid helper's places: `/run/wrappers/bin/polkit-agent-helper-1` (NixOS before polkit 127;
//!   with 127 `security.polkit.enable` installs the socket unit and no wrapper),
//!   `/usr/lib/polkit-1/`, `/usr/libexec/`, `/usr/lib/policykit-1/`; a file counts only if root
//!   owns it with the setuid bit. The protocol is read from polkit's `polkitagentsession.c` and
//!   `polkitagenthelper-pam.c` (127).

use std::ffi::OsString;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use atria_core::{MAX_NAME_CHARS, MAX_TEXT_CHARS, bounded_line};
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::time::timeout;

use crate::state::{Prompt, PromptKind, Secret, UserName};

/// The longest line read from the helper: PAM's own messages are far shorter, and what it relays
/// from modules is not ours to buffer without a limit.
const MAX_LINE: usize = 8 * 1024;
/// How long reaching the helper may take.
const LAUNCH: Duration = Duration::from_secs(5);
const SETUID: u32 = 0o4000;

/// The cookie polkitd gave a request. It lets whoever holds it complete the authentication, so
/// its `Debug` doesn't show it, and it only goes to the helper.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Cookie(pub(crate) String);

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cookie(<redacted>)")
    }
}

/// How the service reaches polkit's helper. Explicit, so that a test can't reach the real one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Helper {
    /// The machine's own: polkit's socket-activated helper where its socket exists (polkit 126
    /// and later with systemd), else the setuid `polkit-agent-helper-1` of the first location that
    /// has one owned by root with the setuid bit.
    Polkit {
        /// The socket a systemd unit runs the helper behind.
        socket: PathBuf,
        /// Where a setuid helper may be, in order.
        setuid: Vec<PathBuf>,
    },
    /// A program run in the helper's place with the user as its argument and the cookie on its
    /// standard input, which speaks the same protocol. For tests: a shell installs it through
    /// code only, never from configuration or the environment, since whatever it is gets the
    /// passwords.
    Program(PathBuf),
}

impl Helper {
    /// The machine's own: polkit's socket, then NixOS's wrapper (`security.wrappers`), then the
    /// paths distributions install it at.
    pub fn system() -> Self {
        Self::Polkit {
            socket: PathBuf::from("/run/polkit/agent-helper.socket"),
            setuid: [
                "/run/wrappers/bin/polkit-agent-helper-1",
                "/usr/lib/polkit-1/polkit-agent-helper-1",
                "/usr/libexec/polkit-agent-helper-1",
                "/usr/lib/policykit-1/polkit-agent-helper-1",
            ]
            .map(PathBuf::from)
            .to_vec(),
        }
    }

    /// Whether a helper can be reached at all.
    ///
    /// # Errors
    ///
    /// What is missing, in a few words.
    pub(crate) fn usable(&self) -> Result<(), String> {
        match self {
            Self::Polkit { socket, setuid } => {
                if socket.exists() || setuid.iter().any(|path| is_setuid_root(path)) {
                    Ok(())
                } else {
                    Err(format!(
                        "no socket {} and no setuid root polkit-agent-helper-1 in {}",
                        socket.display(),
                        setuid
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
            Self::Program(path) => path
                .is_file()
                .ok_or_else(|| format!("no program {}", path.display())),
        }
    }

    /// The directories the helper appears in: where a missing one is created, or an existing one
    /// changes.
    pub(crate) fn watched_directories(&self) -> Vec<PathBuf> {
        let parents = |paths: &[&PathBuf]| {
            paths
                .iter()
                .filter_map(|path| path.parent().map(PathBuf::from))
                .collect::<Vec<_>>()
        };
        match self {
            Self::Polkit { socket, setuid } => {
                parents(&std::iter::once(socket).chain(setuid).collect::<Vec<_>>())
            }
            Self::Program(path) => parents(&[path]),
        }
    }

    /// Starts an authentication of `user` for the request with `cookie`.
    pub(crate) async fn launch(
        &self,
        user: &UserName,
        cookie: &Cookie,
    ) -> Result<Launched, String> {
        timeout(LAUNCH, self.launch_unbounded(user, cookie))
            .await
            .unwrap_or_else(|_elapsed| Err("the helper didn't answer in time".to_owned()))
    }

    async fn launch_unbounded(&self, user: &UserName, cookie: &Cookie) -> Result<Launched, String> {
        match self {
            Self::Polkit { socket, setuid } => {
                if socket.exists() {
                    match UnixStream::connect(socket).await {
                        Ok(stream) => {
                            let (reader, writer) = stream.into_split();
                            let mut launched = Launched::new(reader, writer, None);
                            launched.writer.line(&user.0).await?;
                            launched.writer.line(&cookie.0).await?;
                            return Ok(launched);
                        }
                        Err(error) => tracing::warn!(
                            error = &error as &dyn std::error::Error,
                            "polkit's helper socket doesn't answer: trying the setuid helper"
                        ),
                    }
                }
                let path = setuid
                    .iter()
                    .find(|path| is_setuid_root(path))
                    .ok_or("no helper to run")?;
                spawn(path, user, cookie).await
            }
            Self::Program(path) => spawn(path, user, cookie).await,
        }
    }
}

fn is_setuid_root(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.uid() == 0 && meta.mode() & SETUID != 0)
}

/// The variables the setuid helper keeps (polkitagenthelper-pam.c) for PAM's messages, and so the
/// ones worth giving it.
const KEPT_VARIABLES: [&str; 3] = ["LANG", "LANGUAGE", "LC_MESSAGES"];

fn kept_environment(
    variables: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    variables
        .into_iter()
        .filter(|(name, _)| KEPT_VARIABLES.iter().any(|kept| name == kept))
        .collect()
}

/// Runs the helper with the user as its argument and gives it the cookie on its standard input,
/// where `ps` can't show it.
async fn spawn(path: &Path, user: &UserName, cookie: &Cookie) -> Result<Launched, String> {
    let mut command = Command::new(path);
    command
        .arg(&user.0)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // its diagnostics (`pam_authenticate failed: …`) go to our log
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    command.envs(kept_environment(std::env::vars_os()));
    let mut child = atria_core::spawn_child(command)
        .await
        .map_err(|error| format!("running {}: {error}", path.display()))?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("the helper has no pipes".to_owned());
    };
    let mut launched = Launched::new(stdout, stdin, Some(child));
    launched.writer.line(&cookie.0).await?;
    Ok(launched)
}

/// A running helper: where answers go, and where its lines come from.
pub(crate) struct Launched {
    pub(crate) writer: Writer,
    pub(crate) lines: Lines,
}

impl Launched {
    pub(crate) fn new(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
        child: Option<Child>,
    ) -> Self {
        Self {
            writer: Writer(Box::new(writer)),
            lines: Lines {
                reader: BufReader::new(Box::new(reader)),
                _child: child,
            },
        }
    }
}

/// Answers to the helper.
pub(crate) struct Writer(Box<dyn AsyncWrite + Send + Unpin>);

impl Writer {
    /// Writes `text` and a newline. Text with a line break in it would answer the next question
    /// too: it's refused.
    pub(crate) async fn line(&mut self, text: &str) -> Result<(), String> {
        if text.contains(['\n', '\r']) {
            return Err("a line break in a line to the helper".to_owned());
        }
        let io = async {
            self.0.write_all(text.as_bytes()).await?;
            self.0.write_all(b"\n").await?;
            self.0.flush().await
        };
        io.await
            .map_err(|error| format!("writing to the helper: {error}"))
    }

    pub(crate) async fn secret(&mut self, secret: &Secret) -> Result<(), String> {
        self.line(secret.expose()).await
    }
}

/// What the helper says. A child process, where there is one, is killed when this is dropped (it
/// ends by itself once its standard input closes).
pub(crate) struct Lines {
    reader: BufReader<Box<dyn AsyncRead + Send + Unpin>>,
    _child: Option<Child>,
}

impl Lines {
    /// The next line. Not cancel-safe: run it in a task of its own.
    ///
    /// # Errors
    ///
    /// When the helper ended or said something that isn't the protocol.
    pub(crate) async fn next(&mut self) -> Result<Line, String> {
        let mut raw = Vec::new();
        let read = (&mut self.reader)
            .take(MAX_LINE as u64)
            .read_until(b'\n', &mut raw)
            .await
            .map_err(|error| format!("reading from the helper: {error}"))?;
        if read == 0 {
            return Err("the helper ended".to_owned());
        }
        if raw.pop() != Some(b'\n') {
            return Err("the helper's line has no end or is too long".to_owned());
        }
        parse(&raw).ok_or_else(|| "the helper said something unknown".to_owned())
    }
}

/// One thing the helper said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Line {
    /// A question, to answer with one line.
    Prompt(Prompt),
    /// Text that needs no answer.
    Info(String),
    /// A problem PAM reports.
    Error(String),
    /// Authenticated, and polkitd told.
    Success,
    /// Not authenticated.
    Failure,
}

/// Reads one line without its newline, as polkit's agent does: `g_strcompress` of it, then the
/// prefix. `None` for what isn't the protocol.
pub(crate) fn parse(raw: &[u8]) -> Option<Line> {
    let text = String::from_utf8_lossy(&unescape(raw)).into_owned();
    // a PAM module's text is shown as it wrote it: no control or bidirectional characters
    let after = |prefix: &str, max_chars| {
        text.strip_prefix(prefix)
            .map(|rest| bounded_line(rest, max_chars).trim().to_owned())
    };
    if let Some(question) = after("PAM_PROMPT_ECHO_OFF ", MAX_NAME_CHARS) {
        return Some(Line::Prompt(Prompt {
            kind: PromptKind::Secret,
            text: question,
        }));
    }
    if let Some(question) = after("PAM_PROMPT_ECHO_ON ", MAX_NAME_CHARS) {
        return Some(Line::Prompt(Prompt {
            kind: PromptKind::Visible,
            text: question,
        }));
    }
    if let Some(message) = after("PAM_ERROR_MSG ", MAX_TEXT_CHARS) {
        return Some(Line::Error(message));
    }
    if let Some(message) = after("PAM_TEXT_INFO ", MAX_TEXT_CHARS) {
        return Some(Line::Info(message));
    }
    if text.starts_with("SUCCESS") {
        return Some(Line::Success);
    }
    text.starts_with("FAILURE").then_some(Line::Failure)
}

/// Undoes `g_strescape`: a backslash before a quote or another backslash, `b f n r t v`, or up to
/// three octal digits (a byte); any other escaped character stands for itself, and a trailing
/// backslash is dropped.
fn unescape(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let Some(escaped) = bytes.next() else { break };
        match escaped {
            b'0'..=b'7' => {
                let mut value = u32::from(escaped - b'0');
                for _ in 0..2 {
                    match bytes.peek() {
                        Some(digit @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(digit - b'0');
                            bytes.next();
                        }
                        _ => break,
                    }
                }
                // g_strcompress keeps the low byte, as C's char does
                out.push(value.to_le_bytes()[0]);
            }
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(0x0b),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(kind: PromptKind, text: &str) -> Line {
        Line::Prompt(Prompt {
            kind,
            text: text.to_owned(),
        })
    }

    #[test]
    fn the_five_kinds_of_line_parse() {
        assert_eq!(
            parse(b"PAM_PROMPT_ECHO_OFF Password: "),
            Some(prompt(PromptKind::Secret, "Password:"))
        );
        assert_eq!(
            parse(b"PAM_PROMPT_ECHO_ON login: "),
            Some(prompt(PromptKind::Visible, "login:"))
        );
        assert_eq!(
            parse(b"PAM_ERROR_MSG Authentication failure"),
            Some(Line::Error("Authentication failure".into()))
        );
        assert_eq!(
            parse(b"PAM_TEXT_INFO Place your finger on the reader"),
            Some(Line::Info("Place your finger on the reader".into()))
        );
        assert_eq!(parse(b"SUCCESS"), Some(Line::Success));
        assert_eq!(parse(b"FAILURE"), Some(Line::Failure));
    }

    #[test]
    fn lines_that_are_not_the_protocol_are_refused() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"PAM_PROMPT_ECHO_OFF"), None, "no separator");
        assert_eq!(parse(b"pam_error_msg x"), None);
        assert_eq!(parse(b"Password: "), None);
        assert_eq!(parse(b" SUCCESS"), None);
    }

    #[test]
    fn escapes_are_undone_like_glib_does() {
        assert_eq!(
            parse(br#"PAM_TEXT_INFO tab\there \"quoted\" back\\slash"#),
            Some(Line::Info("tab here \"quoted\" back\\slash".into()))
        );
        // the two UTF-8 bytes of an umlaut, in octal
        assert_eq!(
            parse(br"PAM_ERROR_MSG Passwort f\303\274r"),
            Some(Line::Error("Passwort f\u{fc}r".into()))
        );
        assert_eq!(
            parse(br"PAM_TEXT_INFO a\101b"),
            Some(Line::Info("aAb".into()))
        );
        assert_eq!(
            parse(br"PAM_TEXT_INFO one\ntwo"),
            Some(Line::Info("one two".into()))
        );
        assert_eq!(
            parse(br"PAM_TEXT_INFO ends with a backslash\"),
            Some(Line::Info("ends with a backslash".into()))
        );
    }

    #[test]
    fn a_modules_text_has_no_bidirectional_or_control_characters() {
        assert_eq!(
            parse("PAM_PROMPT_ECHO_OFF Pass\u{202e}drow\u{7}: ".as_bytes()),
            Some(prompt(PromptKind::Secret, "Passdrow:"))
        );
        assert_eq!(
            parse("PAM_TEXT_INFO a\u{2067}b\u{1b}c".as_bytes()),
            Some(Line::Info("abc".into()))
        );
        let long = format!("PAM_ERROR_MSG {}", "x".repeat(1 << 20));
        assert_eq!(
            parse(long.as_bytes()),
            Some(Line::Error("x".repeat(MAX_TEXT_CHARS)))
        );
    }

    #[test]
    fn invalid_utf8_is_replaced_not_refused() {
        assert_eq!(
            parse(br"PAM_ERROR_MSG \377x"),
            Some(Line::Error("\u{fffd}x".into()))
        );
    }

    #[tokio::test]
    async fn lines_are_read_one_at_a_time_until_the_end() {
        let (mut theirs, ours) = tokio::io::duplex(1024);
        let (reader, _writer) = tokio::io::split(ours);
        let mut lines = Launched::new(reader, tokio::io::sink(), None).lines;
        theirs
            .write_all(b"PAM_PROMPT_ECHO_OFF Password: \nFAILURE\n")
            .await
            .unwrap();
        assert_eq!(
            lines.next().await.unwrap(),
            Line::Prompt(Prompt {
                kind: PromptKind::Secret,
                text: "Password:".into()
            })
        );
        assert_eq!(lines.next().await.unwrap(), Line::Failure);
        drop(theirs);
        assert!(lines.next().await.is_err(), "end of file");
    }

    #[test]
    fn the_helper_gets_the_language_variables_and_nothing_else() {
        let variables = ["LANG", "LANGUAGE", "LC_MESSAGES", "LC_ALL", "PATH", "HOME"]
            .map(|name| (OsString::from(name), OsString::from("x")));
        let names: Vec<_> = kept_environment(variables)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["LANG", "LANGUAGE", "LC_MESSAGES"]);
    }

    #[tokio::test]
    async fn a_line_without_an_end_or_beyond_the_limit_is_an_error() {
        let (mut theirs, ours) = tokio::io::duplex(2 * MAX_LINE);
        let (reader, _writer) = tokio::io::split(ours);
        let mut lines = Launched::new(reader, tokio::io::sink(), None).lines;
        theirs.write_all(&vec![b'a'; MAX_LINE + 10]).await.unwrap();
        assert!(lines.next().await.is_err());
        let (mut theirs, ours) = tokio::io::duplex(64);
        let (reader, _writer) = tokio::io::split(ours);
        let mut lines = Launched::new(reader, tokio::io::sink(), None).lines;
        theirs.write_all(b"SUCCESS").await.unwrap();
        drop(theirs);
        assert!(lines.next().await.is_err(), "cut off");
    }

    #[tokio::test]
    async fn an_answer_with_a_line_break_is_not_written() {
        let (ours, mut theirs) = tokio::io::duplex(64);
        let (reader, writer) = tokio::io::split(ours);
        // both halves must go for the other end to read end-of-file
        drop(reader);
        let mut launched = Launched::new(tokio::io::empty(), writer, None);
        assert!(launched.writer.line("one\ntwo").await.is_err());
        assert!(launched.writer.line("a\rb").await.is_err());
        launched.writer.secret(&Secret::from("fine")).await.unwrap();
        drop(launched);
        let mut written = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut theirs, &mut written)
            .await
            .unwrap();
        assert_eq!(written, "fine\n");
    }

    #[test]
    fn a_cookie_is_never_shown() {
        let shown = format!("{:?}", Cookie("c0ffee".into()));
        assert!(!shown.contains("c0ffee"), "{shown}");
    }

    #[test]
    fn an_octal_escape_is_one_byte() {
        assert_eq!(unescape(br"\101\0"), b"A\0");
        assert_eq!(unescape(br"a\\b\n"), b"a\\b\n");
    }

    #[test]
    fn only_a_setuid_file_of_root_is_a_setuid_root_helper() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("helper");
        std::fs::write(&file, "").unwrap();
        // a build sandbox (Nix's) refuses the setuid bit
        match std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o4755)) {
            Ok(()) => assert!(!is_setuid_root(&file), "owned by the test's user, not root"),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                eprintln!("the setuid case skipped: {error}");
            }
            Err(error) => panic!("{error}"),
        }
        assert!(!is_setuid_root(dir.path()), "a directory");
        assert!(!is_setuid_root(&dir.path().join("none")));
    }

    #[test]
    fn a_helper_is_usable_through_its_socket_alone() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("helper.sock");
        let helper = |socket: &Path| Helper::Polkit {
            socket: socket.to_owned(),
            setuid: vec![],
        };
        assert!(helper(&socket).usable().is_err());
        std::fs::write(&socket, "").unwrap();
        assert_eq!(helper(&socket).usable(), Ok(()));
    }
}
