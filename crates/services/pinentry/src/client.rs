//! The pinentry program's side: what the `pinentry-atria` program ([`crate::program`]) runs. Plain
//! blocking I/O on standard input and output (gpg-agent's end of the pipe) and on the shell's
//! socket, without a runtime.
//!
//! [`serve`] runs the Assuan conversation ([`Session`]); an [`Asker`] answers each request:
//! [`Shell`] by asking the running shell, [`Nobody`] by refusing.

use std::fmt;
use std::io::{self, BufRead, Read as _, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zeroize::{Zeroize as _, Zeroizing};

use crate::Error;
use crate::assuan::{MAX_LINE, Outcome, Session, Step, quality_inquiry, quality_score};
use crate::request::{Ask, Reply, Secret, ToProgram, ToShell};

/// How long the shell has to welcome the program.
const WELCOME_WITHIN: Duration = Duration::from_secs(2);

/// The file name of the pinentry service's socket in the shell's per-display runtime directory.
const SOCKET: &str = "pinentry.sock";

/// Where the pinentry service of the shell whose runtime directory is `dir` listens.
#[must_use]
pub(crate) fn socket_in(dir: &Path) -> PathBuf {
    dir.join(SOCKET)
}

/// The sockets a pinentry program tries, in order: the one in `dir` (the runtime directory of
/// the display in `WAYLAND_DISPLAY`), then those of the sibling displays' directories that have
/// one. gpg-agent outlives sessions and doesn't always have this session's `WAYLAND_DISPLAY`.
#[must_use]
pub(crate) fn sockets_in(dir: &Path) -> Vec<PathBuf> {
    let own = socket_in(dir);
    let mut others: Vec<PathBuf> = dir
        .parent()
        .and_then(|parent| std::fs::read_dir(parent).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| socket_in(&entry.path()))
        .filter(|path| *path != own && path.exists())
        .collect();
    others.sort();
    others.insert(0, own);
    others
}

/// What asking gpg-agent for a passphrase's score came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Inquiry {
    /// Its score, from -100 to 100.
    Score(i32),
    /// It answered without one: the bar stays as it is.
    NoScore,
    /// Its pipe is closed, so nobody waits for an answer any more.
    Closed,
}

/// Answers the requests of a [`Session`].
pub(crate) trait Asker {
    /// Asks the user, and returns how that ended. `inquire` asks gpg-agent how good a passphrase
    /// is, which only it can say; once it says [`Inquiry::Closed`] the request should end.
    fn ask(&mut self, ask: Ask, inquire: &mut dyn FnMut(&Secret) -> Inquiry) -> Outcome;
}

/// Asks nobody: every request is refused with `reason`.
#[derive(Debug)]
pub(crate) struct Nobody(pub String);

impl Asker for Nobody {
    fn ask(&mut self, _ask: Ask, _inquire: &mut dyn FnMut(&Secret) -> Inquiry) -> Outcome {
        Outcome::Refused(self.0.clone())
    }
}

/// The running shell, asked over its socket.
#[derive(Debug)]
pub(crate) struct Shell {
    socket: PathBuf,
    connection: Option<Connection>,
}

#[derive(Debug)]
struct Connection {
    read: LineReader,
    write: UnixStream,
}

/// The longest line the shell sends: a passphrase, which JSON may escape to six bytes a character,
/// and the line's other fields.
const MAX_SHELL_LINE: usize = 16 * 1024;

/// Reads the shell's lines into a buffer reserved once, whose bytes are overwritten as soon as a
/// line is used. A `BufReader`'s buffer can't be wiped, and a passphrase passes through it.
struct LineReader {
    stream: UnixStream,
    buffer: Zeroizing<Vec<u8>>,
    /// The unused bytes are `buffer[start..end]`.
    start: usize,
    end: usize,
}

impl fmt::Debug for LineReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LineReader").finish_non_exhaustive()
    }
}

impl LineReader {
    fn new(stream: UnixStream) -> Self {
        let buffer = Zeroizing::new(vec![0; MAX_SHELL_LINE]);
        atria_core::lock_pages(&buffer);
        Self {
            stream,
            buffer,
            start: 0,
            end: 0,
        }
    }

    /// Hands the next line, without its line feed, to `parse`, then wipes it. `None` when the
    /// shell hung up.
    ///
    /// # Errors
    ///
    /// The stream's, including a read timeout; `InvalidData` for a line longer than
    /// [`MAX_SHELL_LINE`].
    fn with_line<R>(&mut self, parse: impl FnOnce(&[u8]) -> R) -> io::Result<Option<R>> {
        loop {
            let unused = self.buffer.get(self.start..self.end).unwrap_or_default();
            if let Some(length) = unused.iter().position(|&byte| byte == b'\n') {
                let line_end = self.start.saturating_add(length);
                let result = parse(self.buffer.get(self.start..line_end).unwrap_or_default());
                if let Some(used) = self.buffer.get_mut(self.start..=line_end) {
                    used.zeroize();
                }
                self.start = line_end.saturating_add(1);
                if self.start == self.end {
                    self.start = 0;
                    self.end = 0;
                }
                return Ok(Some(result));
            }
            if self.start > 0 {
                let kept = self.end.saturating_sub(self.start);
                self.buffer.copy_within(self.start..self.end, 0);
                if let Some(stale) = self.buffer.get_mut(kept..self.end) {
                    stale.zeroize();
                }
                self.start = 0;
                self.end = kept;
            }
            let Some(room) = self
                .buffer
                .get_mut(self.end..)
                .filter(|room| !room.is_empty())
            else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a line from the shell is too long",
                ));
            };
            let read = self.stream.read(room)?;
            if read == 0 {
                return Ok(None);
            }
            self.end = self.end.saturating_add(read);
        }
    }
}

impl Shell {
    /// Looks for a shell on `sockets`, in order; the first that answers is used.
    pub(crate) fn find(sockets: &[PathBuf]) -> Option<Self> {
        sockets
            .iter()
            .find_map(|socket| match Connection::open(socket) {
                Ok(connection) => Some(Self {
                    socket: socket.clone(),
                    connection: Some(connection),
                }),
                Err(error) => {
                    tracing::debug!(
                        socket = %socket.display(),
                        error = &error as &dyn std::error::Error,
                        "no shell here"
                    );
                    None
                }
            })
    }
}

impl Connection {
    /// Connects and waits for the shell's welcome.
    fn open(socket: &Path) -> Result<Self, Error> {
        let write = UnixStream::connect(socket).map_err(|source| Error::Connect {
            path: socket.to_owned(),
            source,
        })?;
        let read = write.try_clone().map_err(|source| Error::Io {
            peer: "the shell",
            source,
        })?;
        read.set_read_timeout(Some(WELCOME_WITHIN))
            .map_err(|source| Error::Io {
                peer: "the shell",
                source,
            })?;
        let mut connection = Self {
            read: LineReader::new(read),
            write,
        };
        connection.send(&ToShell::Hello)?;
        match connection.receive()? {
            Some(ToProgram::Welcome) => Ok(connection),
            _ => Err(Error::Io {
                peer: "the shell",
                source: io::Error::new(io::ErrorKind::InvalidData, "no welcome"),
            }),
        }
    }

    fn send(&mut self, message: &ToShell) -> Result<(), Error> {
        let mut line = serde_json::to_vec(message).map_err(Error::Protocol)?;
        line.push(b'\n');
        self.write.write_all(&line).map_err(|source| Error::Io {
            peer: "the shell",
            source,
        })
    }

    /// The shell's next message; `None` when it hung up.
    fn receive(&mut self) -> Result<Option<ToProgram>, Error> {
        self.read
            .with_line(|line| serde_json::from_slice(line).map_err(Error::Protocol))
            .map_err(|source| Error::Io {
                peer: "the shell",
                source,
            })?
            .transpose()
    }
}

impl Asker for Shell {
    fn ask(&mut self, ask: Ask, inquire: &mut dyn FnMut(&Secret) -> Inquiry) -> Outcome {
        let mut timeout = (ask.timeout > 0).then(|| Duration::from_secs(u64::from(ask.timeout)));
        let started = Instant::now();
        let mut connection = match self.connection.take() {
            Some(connection) => connection,
            None => match Connection::open(&self.socket) {
                Ok(connection) => connection,
                Err(_) => return Outcome::Refused("the shell is gone".to_owned()),
            },
        };
        if let Err(error) = connection.send(&ToShell::Ask(Box::new(ask))) {
            tracing::warn!(error = &error as &dyn std::error::Error, "asking the shell");
            return Outcome::Refused("the shell can't be reached".to_owned());
        }
        loop {
            let remaining = timeout.map(|timeout| timeout.saturating_sub(started.elapsed()));
            if remaining == Some(Duration::ZERO) {
                // dropping the connection ends the request in the shell
                return Outcome::TimedOut;
            }
            if connection.read.stream.set_read_timeout(remaining).is_err() {
                return Outcome::Refused("the shell can't be reached".to_owned());
            }
            match connection.receive() {
                Ok(Some(ToProgram::Answer(answer))) => {
                    self.connection = Some(connection);
                    return outcome(answer);
                }
                Ok(Some(ToProgram::CheckQuality(pin))) => {
                    match inquire(&pin) {
                        Inquiry::Score(score) => {
                            if connection.send(&ToShell::Quality(score)).is_err() {
                                return Outcome::Refused("the shell is gone".to_owned());
                            }
                        }
                        Inquiry::NoScore => {}
                        // dropping the connection ends the request in the shell
                        Inquiry::Closed => return Outcome::Refused("gpg-agent is gone".to_owned()),
                    }
                }
                Ok(Some(ToProgram::StopTimeout)) => timeout = None,
                Ok(Some(ToProgram::Welcome)) => {}
                Ok(None) => return Outcome::Refused("the shell is gone".to_owned()),
                Err(Error::Io { source, .. })
                    if matches!(
                        source.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Outcome::TimedOut;
                }
                Err(error) => {
                    tracing::warn!(
                        error = &error as &dyn std::error::Error,
                        "the shell's answer"
                    );
                    return Outcome::Refused("the shell can't be understood".to_owned());
                }
            }
        }
    }
}

fn outcome(answer: Reply) -> Outcome {
    match answer {
        Reply::Pin { pin, repeated } => Outcome::Pin { pin, repeated },
        Reply::Confirmed => Outcome::Confirmed,
        Reply::NotConfirmed => Outcome::NotConfirmed,
        Reply::Cancelled => Outcome::Cancelled,
        Reply::Refused(reason) => Outcome::Refused(reason),
    }
}

/// Speaks the pinentry protocol on `input` and `output` until `BYE` or the end of the input, asking
/// `asker` for each request. `pid` and `owner` (user and group id) answer `GETINFO`.
///
/// What gpg-agent sends carries no passphrase, so `input` may be buffered; what goes to `output`
/// does, so `output` should not buffer (the lines are wiped when written, a buffer isn't).
///
/// # Errors
///
/// [`Error::Io`] when `input` or `output` fails.
pub(crate) fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    asker: &mut dyn Asker,
    pid: u32,
    owner: (u32, u32),
) -> Result<(), Error> {
    let io = |source| Error::Io {
        peer: "gpg-agent",
        source,
    };
    let mut session = Session::new(pid, owner);
    write_lines(&mut output, &[Session::greeting()]).map_err(io)?;
    while let Some(line) = read_line(&mut input).map_err(io)? {
        match session.feed(&line) {
            Step::Reply(lines) => write_lines(&mut output, &lines).map_err(io)?,
            Step::Bye(lines) => {
                write_lines(&mut output, &lines).map_err(io)?;
                return Ok(());
            }
            Step::Ask(ask) => {
                let mut closed = false;
                let outcome = asker.ask(*ask, &mut |pin| {
                    let inquiry = inquire(&mut input, &mut output, pin);
                    closed |= inquiry == Inquiry::Closed;
                    inquiry
                });
                if closed {
                    return Ok(());
                }
                write_lines(&mut output, &session.finish(outcome)).map_err(io)?;
            }
        }
    }
    Ok(())
}

/// Asks gpg-agent for a passphrase's score.
fn inquire(input: &mut impl BufRead, output: &mut impl Write, pin: &Secret) -> Inquiry {
    if write_lines(output, &[quality_inquiry(pin)]).is_err() {
        return Inquiry::Closed;
    }
    let mut data = Vec::new();
    loop {
        // an unreadable pipe is as closed as an ended one
        let Ok(Some(line)) = read_line(input) else {
            return Inquiry::Closed;
        };
        if line == "END" {
            break;
        }
        if line == "CAN" || line.starts_with("ERR") {
            return Inquiry::NoScore;
        }
        data.push(line);
    }
    quality_score(data.iter().map(String::as_str)).map_or(Inquiry::NoScore, Inquiry::Score)
}

fn write_lines(output: &mut impl Write, lines: &[impl AsRef<str>]) -> io::Result<()> {
    for line in lines {
        output.write_all(line.as_ref().as_bytes())?;
        output.write_all(b"\n")?;
    }
    output.flush()
}

/// The next line without its line feed; `None` at the end of the input. A line longer than
/// Assuan allows is returned cut at the limit, which [`Session::feed`] refuses, and the rest of
/// it is skipped.
fn read_line(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    // the longest line, its carriage return and its line feed
    let limit = u64::try_from(MAX_LINE + 2).unwrap_or(u64::MAX);
    let read = input.by_ref().take(limit).read_until(b'\n', &mut bytes)?;
    if read == 0 {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    } else if bytes.len() >= MAX_LINE + 2 {
        let mut rest = Vec::new();
        input.read_until(b'\n', &mut rest)?;
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn a_pinentry_program_tries_its_own_display_first_and_then_the_others() {
        let root = TempDir::new().unwrap();
        for display in ["wayland-1", "wayland-test", "wayland-2"] {
            let dir = root.path().join(display);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(socket_in(&dir), "").unwrap();
        }
        // a display without a pinentry socket isn't tried
        std::fs::create_dir_all(root.path().join("wayland-3")).unwrap();
        let dirs: Vec<_> = sockets_in(&root.path().join("wayland-test"))
            .iter()
            .map(|path| path.parent().unwrap().file_name().unwrap().to_owned())
            .collect();
        assert_eq!(dirs, ["wayland-test", "wayland-1", "wayland-2"]);
    }

    /// Gives each request the next outcome and remembers the asks.
    struct Script {
        outcomes: Vec<Outcome>,
        asks: Vec<Ask>,
        score: Option<Secret>,
        scored: Option<Inquiry>,
    }

    impl Asker for Script {
        fn ask(&mut self, ask: Ask, inquire: &mut dyn FnMut(&Secret) -> Inquiry) -> Outcome {
            self.asks.push(ask);
            if let Some(pin) = &self.score {
                self.scored = Some(inquire(pin));
            }
            self.outcomes.remove(0)
        }
    }

    fn run(input: &str, script: &mut Script) -> String {
        let mut output = Vec::new();
        serve(
            Cursor::new(input.as_bytes().to_vec()),
            &mut output,
            script,
            7,
            (1, 2),
        )
        .unwrap();
        String::from_utf8(output).unwrap()
    }

    fn script(outcomes: Vec<Outcome>) -> Script {
        Script {
            outcomes,
            asks: Vec::new(),
            score: None,
            scored: None,
        }
    }

    fn pair() -> (LineReader, UnixStream) {
        let (read, write) = UnixStream::pair().unwrap();
        (LineReader::new(read), write)
    }

    fn next(reader: &mut LineReader) -> Option<String> {
        reader
            .with_line(|line| String::from_utf8_lossy(line).into_owned())
            .unwrap()
    }

    #[test]
    fn lines_come_out_one_by_one_and_the_buffer_is_wiped_behind_them() {
        let (mut reader, mut write) = pair();
        write.write_all(b"first\nsecond\npart").unwrap();
        assert_eq!(next(&mut reader).as_deref(), Some("first"));
        assert_eq!(next(&mut reader).as_deref(), Some("second"));
        write.write_all(b"ial\n").unwrap();
        assert_eq!(next(&mut reader).as_deref(), Some("partial"));
        assert!(
            reader.buffer.iter().all(|&byte| byte == 0),
            "bytes were left"
        );
        drop(write);
        assert_eq!(next(&mut reader), None);
    }

    #[test]
    fn a_line_longer_than_the_buffer_is_refused() {
        let (mut reader, mut write) = pair();
        let writer = std::thread::spawn(move || {
            // the peer may hang up once the reader gave up
            let _unfinished = write.write_all(&vec![b'x'; MAX_SHELL_LINE + 1]);
        });
        let error = reader.with_line(|_line| ()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        drop(reader);
        writer.join().unwrap();
    }

    #[test]
    fn a_line_that_starts_late_in_the_buffer_still_fits() {
        let (mut reader, mut write) = pair();
        let almost = "y".repeat(MAX_SHELL_LINE - 10);
        write.write_all(format!("{almost}\n").as_bytes()).unwrap();
        assert_eq!(next(&mut reader).map(|line| line.len()), Some(almost.len()));
        let second = "z".repeat(MAX_SHELL_LINE - 2);
        write.write_all(format!("{second}\n").as_bytes()).unwrap();
        assert_eq!(next(&mut reader).as_deref(), Some(second.as_str()));
    }

    #[test]
    fn a_whole_getpin_conversation() {
        let mut script = script(vec![Outcome::Pin {
            pin: Secret::from("hunter 2"),
            repeated: false,
        }]);
        let output = run(
            "OPTION ttyname=/dev/tty\nGETINFO pid\nSETDESC Unlock%0Athe key\nSETPROMPT Passphrase:\nGETPIN\nBYE\n",
            &mut script,
        );
        assert_eq!(
            output,
            "OK Pleased to meet you\nOK\nD 7\nOK\nOK\nOK\nD hunter 2\nOK\nOK closing connection\n"
        );
        assert_eq!(script.asks.len(), 1);
        assert_eq!(script.asks[0].description, "Unlock\nthe key");
    }

    #[test]
    fn an_error_outcome_is_the_agents_error_line() {
        let mut script = script(vec![Outcome::Cancelled, Outcome::NotConfirmed]);
        let output = run("GETPIN\nCONFIRM\n", &mut script);
        assert_eq!(
            output,
            "OK Pleased to meet you\nERR 83886179 Operation cancelled <Pinentry>\nERR 83886194 Not confirmed <Pinentry>\n"
        );
    }

    #[test]
    fn nobody_refuses_with_a_cancelled_error() {
        let mut output = Vec::new();
        serve(
            Cursor::new(b"GETPIN\n".to_vec()),
            &mut output,
            &mut Nobody("no shell".into()),
            1,
            (1, 1),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "OK Pleased to meet you\nERR 83886179 Operation cancelled: no shell <Pinentry>\n"
        );
    }

    #[test]
    fn the_quality_of_a_passphrase_is_asked_of_the_agent() {
        let mut script = script(vec![Outcome::Cancelled]);
        script.score = Some(Secret::from("abc def"));
        let output = run("GETPIN\nD 55\nEND\n", &mut script);
        assert_eq!(script.scored, Some(Inquiry::Score(55)));
        assert!(output.contains("INQUIRE QUALITY abc+def\n"), "{output}");
    }

    #[test]
    fn a_refused_inquiry_is_no_score() {
        let mut script = script(vec![Outcome::Cancelled]);
        script.score = Some(Secret::from("abc"));
        run("GETPIN\nCAN\n", &mut script);
        assert_eq!(script.scored, Some(Inquiry::NoScore));
    }

    #[test]
    fn gpg_agent_closing_the_pipe_during_an_inquiry_ends_the_request() {
        let mut script = script(vec![Outcome::Cancelled]);
        script.score = Some(Secret::from("abc"));
        let output = run("GETPIN\n", &mut script);
        assert_eq!(script.scored, Some(Inquiry::Closed));
        assert!(output.ends_with("INQUIRE QUALITY abc\n"), "{output}");
    }

    #[test]
    fn a_line_that_is_too_long_is_refused_and_skipped() {
        let mut script = script(vec![]);
        let long = format!("SETDESC {}\nNOP\n", "x".repeat(3000));
        let output = run(&long, &mut script);
        assert_eq!(
            output,
            "OK Pleased to meet you\nERR 536871175 Line too long <Pinentry>\nOK\n"
        );
    }

    #[test]
    fn a_line_of_exactly_the_longest_length_is_taken_with_or_without_a_carriage_return() {
        let mut script = script(vec![]);
        let longest = format!("SETDESC {}", "x".repeat(MAX_LINE - "SETDESC ".len()));
        let input = format!("{longest}\n{longest}\r\n{longest}x\nNOP\n");
        assert_eq!(
            run(&input, &mut script),
            "OK Pleased to meet you\nOK\nOK\nERR 536871175 Line too long <Pinentry>\nOK\n"
        );
    }

    #[test]
    fn the_end_of_the_input_ends_the_session() {
        let mut script = script(vec![]);
        assert_eq!(run("NOP", &mut script), "OK Pleased to meet you\nOK\n");
    }

    mod shell {
        use std::assert_matches;
        use std::os::unix::net::UnixListener;
        use std::thread::{self, JoinHandle};

        use super::*;

        /// A shell that welcomes, reads one ask, and then runs `then` on the connection.
        fn fake(
            then: impl FnOnce(&mut UnixStream) + Send + 'static,
        ) -> (TempDir, PathBuf, JoinHandle<()>) {
            let dir = TempDir::new().unwrap();
            let socket = socket_in(dir.path());
            let listener = UnixListener::bind(&socket).unwrap();
            let handle = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = LineReader::new(stream.try_clone().unwrap());
                let hello = reader.with_line(<[u8]>::to_vec).unwrap().unwrap();
                assert_eq!(hello, br#""Hello""#);
                stream.write_all(b"\"Welcome\"\n").unwrap();
                let ask = reader.with_line(<[u8]>::to_vec).unwrap().unwrap();
                assert!(
                    ask.starts_with(br#"{"Ask":"#),
                    "{}",
                    String::from_utf8_lossy(&ask)
                );
                then(&mut stream);
            });
            (dir, socket, handle)
        }

        fn ask_with_timeout(socket: &Path, timeout: u32) -> (Outcome, Duration) {
            let missing = socket.with_file_name("none.sock");
            let mut shell = Shell::find(&[missing, socket.to_owned()]).expect("a shell is found");
            let started = Instant::now();
            let outcome = shell.ask(
                Ask {
                    timeout,
                    ..Ask::default()
                },
                &mut |_| Inquiry::NoScore,
            );
            (outcome, started.elapsed())
        }

        #[test]
        fn a_shell_that_welcomes_is_found_and_its_answer_is_the_outcome() {
            let (_dir, socket, handle) = fake(|stream| {
                stream.write_all(b"{\"Answer\":\"Cancelled\"}\n").unwrap();
            });
            let (outcome, _) = ask_with_timeout(&socket, 0);
            assert_eq!(outcome, Outcome::Cancelled);
            handle.join().unwrap();
        }

        #[test]
        fn no_timeout_waits_for_a_late_answer() {
            let (_dir, socket, handle) = fake(|stream| {
                let (_held, never) = std::sync::mpsc::channel::<()>();
                assert!(never.recv_timeout(Duration::from_millis(300)).is_err());
                stream.write_all(b"{\"Answer\":\"Confirmed\"}\n").unwrap();
            });
            let (outcome, _) = ask_with_timeout(&socket, 0);
            assert_eq!(outcome, Outcome::Confirmed);
            handle.join().unwrap();
        }

        #[test]
        fn a_silent_shell_times_the_request_out_after_its_timeout() {
            let (_dir, socket, handle) = fake(|stream| {
                let mut rest = Vec::new();
                drop(stream.read_to_end(&mut rest));
            });
            let (outcome, took) = ask_with_timeout(&socket, 1);
            assert_eq!(outcome, Outcome::TimedOut);
            assert!(took >= Duration::from_millis(900), "{took:?}");
            handle.join().unwrap();
        }

        #[test]
        fn a_stopped_timeout_lets_the_shell_answer_late() {
            let (_dir, socket, handle) = fake(|stream| {
                stream.write_all(b"\"StopTimeout\"\n").unwrap();
                let (_held, never) = std::sync::mpsc::channel::<()>();
                assert!(never.recv_timeout(Duration::from_millis(1500)).is_err());
                stream.write_all(b"{\"Answer\":\"Confirmed\"}\n").unwrap();
            });
            let (outcome, took) = ask_with_timeout(&socket, 1);
            assert_eq!(outcome, Outcome::Confirmed);
            assert!(took >= Duration::from_millis(1400), "{took:?}");
            handle.join().unwrap();
        }

        #[test]
        fn an_answer_that_is_not_understood_is_a_refusal() {
            let (_dir, socket, handle) = fake(|stream| {
                stream.write_all(b"nonsense\n").unwrap();
            });
            let (outcome, _) = ask_with_timeout(&socket, 0);
            assert_matches!(outcome, Outcome::Refused(_));
            handle.join().unwrap();
        }

        #[test]
        fn a_line_too_long_is_a_refusal_not_a_timeout() {
            let (_dir, socket, handle) = fake(|stream| {
                stream.write_all(&vec![b'x'; MAX_SHELL_LINE + 10]).unwrap();
            });
            let (outcome, _) = ask_with_timeout(&socket, 0);
            assert_matches!(outcome, Outcome::Refused(_));
            handle.join().unwrap();
        }

        #[test]
        fn lines_longer_than_the_buffer_arrive_whole_across_reads() {
            let (mut shell, mut client) = UnixStream::pair().unwrap();
            let first = "a".repeat(10_000);
            let second = "b".repeat(10_000);
            shell
                .write_all(format!("{first}\n{second}\n").as_bytes())
                .unwrap();
            let mut reader = LineReader::new(client.try_clone().unwrap());
            let line = |reader: &mut LineReader| {
                reader
                    .with_line(|line| String::from_utf8(line.to_vec()).unwrap())
                    .unwrap()
                    .unwrap()
            };
            assert_eq!(line(&mut reader), first);
            assert_eq!(line(&mut reader), second);

            shell.write_all(&vec![b'c'; MAX_SHELL_LINE]).unwrap();
            let error = reader.with_line(<[u8]>::to_vec).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            drop(client.flush());
        }
    }
}

#[cfg(test)]
mod properties {
    use std::io::BufReader;

    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    fn read_all(stream: &[u8], capacity: usize) -> Vec<String> {
        let mut input = BufReader::with_capacity(capacity, stream);
        let mut lines = Vec::new();
        while let Ok(Some(line)) = read_line(&mut input) {
            lines.push(line);
        }
        lines
    }

    fn lengths() -> impl Strategy<Value = usize> {
        prop_oneof![0_usize..20, MAX_LINE - 3..MAX_LINE + 6, Just(MAX_LINE * 5)]
    }

    proptest! {
        #[test]
        fn lines_of_any_bytes_are_read_the_same_whatever_the_buffer(
            stream in vec(any::<u8>(), 0..400),
            capacity in 1_usize..64,
        ) {
            prop_assert_eq!(read_all(&stream, capacity), read_all(&stream, 8 * 1024));
        }

        #[test]
        fn every_line_is_read_and_cut_at_the_limit(
            sizes in vec(lengths(), 0..5),
            capacity in prop_oneof![Just(1_usize), Just(7), Just(8 * 1024)],
        ) {
            let mut stream = Vec::new();
            for size in &sizes {
                stream.extend(std::iter::repeat_n(b'a', *size));
                stream.push(b'\n');
            }
            let read = read_all(&stream, capacity);
            prop_assert_eq!(read.len(), sizes.len());
            for (line, size) in read.iter().zip(&sizes) {
                prop_assert_eq!(line.len(), (*size).min(MAX_LINE + 2));
            }
        }
    }
}
