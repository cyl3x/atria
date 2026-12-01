//! A source: what to read a value from, and how a read can fail.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::PollNext;
use atria_core::definition::{Shape, Value};
use atria_core::{
    Detail, FileEvent, FileWatch, FileWatchError, ProcessError, Recover, Recovery, WatchId,
    error_chain,
};
use rustix::fs::{CWD, Mode, OFlags};

use crate::SourceFailureReason;

/// A command that runs longer than this is ended; its value stays as it was.
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// The most of a file that is read: what a file source holds is a value, not a log.
const MAX_FILE: u64 = 1024 * 1024;

/// Something to read a value from. Two equal ones are one source.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Shape)]
#[shape(name = "Source")]
pub struct Spec {
    /// A shell command (`sh -c`) whose output, trimmed, is the value. Text from outside (a window
    /// title, a notification) goes into `input`, never into the command line.
    pub command: String,
    /// A regular file whose contents, trimmed, are the value; read instead of running `command`.
    /// A leading `~/` is the home directory (`$HOME`); no other expansion. A named pipe, a device
    /// and a directory are refused. A file that isn't there is read once it appears, even under
    /// a directory that isn't there yet; `watch` isn't needed for that.
    pub file: String,
    /// How often it's read again, at the multiples of the interval on the wall clock (so reads
    /// share wakeups with other timers, and a refresh doesn't move them); zero reads it once, and
    /// again on `Sources.refresh`.
    pub interval: Interval,
    /// Reads `file` again when it changes (inotify on its directory, so a file replaced by a
    /// rename counts), without polling; `interval` still applies beside it, if set. Only regular
    /// files announce changes: the kernel doesn't for `/proc` and `/sys`, which need an
    /// `interval`.
    pub watch: bool,
    /// Keeps `command` running and takes every line it prints as the new value.
    pub follow: bool,
    /// Text for the command's stdin, which is closed after it. Unlike the command line, stdin
    /// can't be read through `/proc`, so it is where a secret goes; it is never logged.
    pub input: Input,
}

impl Spec {
    /// Whether it has something to read.
    pub(crate) fn is_readable(&self) -> bool {
        !self.command.is_empty() || !self.file.is_empty()
    }

    /// Whether it keeps a command running instead of reading.
    pub(crate) fn follows(&self) -> bool {
        self.follow && self.file.is_empty()
    }
}

/// A `duration` a source is read at: a negative one counts as zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Interval(pub Duration);

impl Shape for Interval {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("duration")
    }

    fn to_value(&self) -> Value {
        self.0.to_value()
    }

    fn from_value(value: &Value) -> Option<Self> {
        // Slint's durations are milliseconds
        let read = value
            .as_number()
            .and_then(|ms| Duration::try_from_secs_f64(ms / 1000.0).ok());
        Some(Self(read.unwrap_or(Duration::ZERO)))
    }
}

/// What a command reads from its stdin. Never printed: it may be a secret.
#[derive(Clone, PartialEq, Eq, Hash, Default)]
pub struct Input(pub String);

impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Input(..)")
    }
}

impl Shape for Input {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("string")
    }

    /// Never needed: an input only comes from a config. It is empty, so it can't be written to a
    /// window.
    fn to_value(&self) -> Value {
        Value::String(String::new())
    }

    fn from_value(value: &Value) -> Option<Self> {
        value.as_str().map(|text| Self(text.to_owned()))
    }

    /// The text itself, so that two inputs that differ hash apart though neither is shown.
    fn hash_value(&self, mut state: &mut dyn Hasher) {
        self.0.hash(&mut state);
    }
}

/// Why a read failed, as the source's row shows it.
#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) reason: SourceFailureReason,
    /// Whether another read after a backoff may succeed; otherwise it waits for a refresh, or for
    /// a file to appear.
    pub(crate) retry: bool,
    /// What the system said, for the log.
    pub(crate) detail: String,
}

impl Failure {
    /// A command that isn't there waits for a refresh, as nothing says when a program is
    /// installed; any other failure is tried again.
    pub(crate) fn of_process(error: &ProcessError) -> Self {
        let there = error.recovery() != Recovery::Unavailable;
        let reason = match error {
            ProcessError::TimedOut { .. } => SourceFailureReason::TimedOut,
            _ if there => SourceFailureReason::Failed,
            _ => SourceFailureReason::NotFound,
        };
        Self {
            reason,
            retry: there,
            detail: error_chain(error),
        }
    }

    pub(crate) fn of_read(error: &io::Error) -> Self {
        let (reason, retry) = match error.kind() {
            io::ErrorKind::NotFound => (SourceFailureReason::NotFound, false),
            io::ErrorKind::PermissionDenied => (SourceFailureReason::NotAllowed, true),
            io::ErrorKind::InvalidInput => (SourceFailureReason::NotSupported, false),
            _ => (SourceFailureReason::Failed, true),
        };
        Self {
            reason,
            retry,
            detail: error_chain(error),
        }
    }

    /// Whether the file isn't there, so a watch waits for it.
    pub(crate) fn is_missing(&self) -> bool {
        self.reason == SourceFailureReason::NotFound && !self.retry
    }
}

/// A file's watch, which a source places before its first read.
#[derive(Debug)]
pub(crate) struct Watched {
    pub(crate) watch: FileWatch,
    pub(crate) id: WatchId,
}

impl PollNext for Watched {
    type Item = Result<FileEvent, FileWatchError>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.watch.poll_next(cx)
    }
}

/// The path a source's `file` names: a leading `~/` is `home`, which is empty when `$HOME` isn't
/// set and then leaves the text as it is. Nothing else is expanded.
pub(crate) fn file_path(file: &str, home: &str) -> PathBuf {
    match file.strip_prefix("~/") {
        Some(rest) if !home.is_empty() => Path::new(home).join(rest),
        _ => PathBuf::from(file),
    }
}

/// The contents of the regular file `file`, at most [`MAX_FILE`] bytes.
///
/// The file is opened without blocking and checked before it is read: a named pipe would hold the
/// thread until a writer comes, and the blocking pool has few.
pub(crate) fn read_file(file: &Path) -> io::Result<String> {
    let opened = rustix::fs::openat(
        CWD,
        file,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let opened = std::fs::File::from(opened);
    if !opened.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file: follow `cat` for a pipe",
        ));
    }
    let mut bytes = Vec::new();
    opened.take(MAX_FILE).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Watches `file`'s name in its directory, or in the nearest ancestor that exists when its own
/// directory doesn't, so that a file in a directory that appears later is seen appearing. A watch
/// on the file itself would end when an editor or `mv` replaces it. Replaces `placed`. With
/// `contents`, writes to the file are reported too, not only names appearing and going.
///
/// # Errors
///
/// As [`FileWatch::add_name`], except that a missing directory is followed from above.
pub(crate) fn place(
    watch: &mut FileWatch,
    file: &Path,
    contents: bool,
    placed: Option<WatchId>,
) -> Result<WatchId, FileWatchError> {
    if let Some(placed) = placed {
        watch.remove(&placed);
    }
    for (depth, candidate) in file.ancestors().enumerate() {
        let detail = if contents && depth == 0 {
            Detail::Contents
        } else {
            Detail::Names
        };
        match watch.add_name(candidate, detail) {
            Err(FileWatchError::Missing { .. }) => {}
            placed => return placed,
        }
    }
    Err(FileWatchError::Missing {
        path: file.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use atria_core::definition::Value;
    use tempfile::tempdir;

    use super::*;

    pub(crate) fn spec(command: &str) -> Spec {
        Spec {
            command: command.into(),
            file: String::new(),
            interval: Interval(Duration::ZERO),
            watch: false,
            follow: false,
            input: Input::default(),
        }
    }

    #[test]
    fn a_source_arrives_as_the_config_wrote_it() {
        let row = Value::record([
            ("command", "echo 1".into()),
            ("file", "".into()),
            ("interval", Value::Number(-5.0)),
            ("follow", true.into()),
            ("watch", false.into()),
            ("input", "secret".into()),
        ]);
        let spec = Spec::from_value(&row).unwrap();
        assert_eq!(
            spec.interval,
            Interval(Duration::ZERO),
            "a negative interval reads once"
        );
        assert!(spec.follow && !spec.watch);
        assert_eq!(spec.input, Input("secret".into()));
        assert!(!format!("{spec:?}").contains("secret"));
    }

    #[test]
    fn sources_that_differ_only_in_their_input_are_two() {
        let (mut one, mut other) = (spec("cat"), spec("cat"));
        one.input = Input("a".into());
        other.input = Input("b".into());
        assert_ne!(one, other);
        let hashed = |spec: &Spec| {
            let mut hasher = std::hash::DefaultHasher::new();
            spec.hash(&mut hasher);
            hasher.finish()
        };
        assert_ne!(hashed(&one), hashed(&other));
    }

    #[test]
    fn a_leading_tilde_slash_is_the_home_directory() {
        assert_eq!(
            file_path("~/.cache/note", "/home/ann"),
            Path::new("/home/ann/.cache/note")
        );
        for same in ["/etc/note", "note", "~", "~ann/note", "$HOME/note", "a/~/b"] {
            assert_eq!(file_path(same, "/home/ann"), Path::new(same), "{same}");
        }
        assert_eq!(file_path("~/note", ""), Path::new("~/note"), "no home");
    }

    #[test]
    fn only_a_regular_file_is_read() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("value");
        std::fs::write(&file, " 7 \n").unwrap();
        assert_eq!(read_file(&file).unwrap(), " 7 \n");
        let link = dir.path().join("link");
        symlink(&file, &link).unwrap();
        assert_eq!(read_file(&link).unwrap(), " 7 \n", "a link to one is one");

        let refusal = read_file(dir.path()).unwrap_err();
        assert_eq!(refusal.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            read_file(&dir.path().join("missing")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let failure = Failure::of_read(&refusal);
        assert_eq!(
            (failure.reason, failure.retry),
            (SourceFailureReason::NotSupported, false)
        );
    }

    #[test]
    fn a_named_pipe_is_refused_at_once_without_a_writer() {
        let dir = tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        rustix::fs::mknodat(
            CWD,
            &pipe,
            rustix::fs::FileType::Fifo,
            Mode::from_raw_mode(0o644),
            0,
        )
        .unwrap();
        // a blocking open would wait here for a writer that never comes
        let refusal = read_file(&pipe).unwrap_err();
        assert_eq!(refusal.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_file_is_cut_at_the_limit() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("big");
        std::fs::write(&file, vec![b'x'; 2 * 1024 * 1024]).unwrap();
        assert_eq!(read_file(&file).unwrap().len(), 1024 * 1024);
    }

    #[test]
    fn failures_say_whether_to_wait_or_try_again() {
        let kinds = [
            (
                io::ErrorKind::NotFound,
                SourceFailureReason::NotFound,
                false,
            ),
            (
                io::ErrorKind::PermissionDenied,
                SourceFailureReason::NotAllowed,
                true,
            ),
            (io::ErrorKind::TimedOut, SourceFailureReason::Failed, true),
        ];
        for (kind, reason, retry) in kinds {
            let failure = Failure::of_read(&io::Error::from(kind));
            assert_eq!((failure.reason, failure.retry), (reason, retry), "{kind:?}");
        }
        assert!(Failure::of_read(&io::Error::from(io::ErrorKind::NotFound)).is_missing());
        assert!(!Failure::of_read(&io::Error::from(io::ErrorKind::TimedOut)).is_missing());
    }
}
