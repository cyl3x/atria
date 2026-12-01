//! niri's socket on tokio: one JSON value per line, in both directions. A request connection takes
//! several requests, one reply line each; an `EventStream` request turns a connection into a stream
//! of event lines that never takes another request.

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;

use atria_core::actor::PollNext;

use crate::Error;

/// niri answers at once; a reply this late means it is stuck, and a run that waited longer would
/// show a state nobody refreshes.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// More than any list of windows, so a line that doesn't end can't fill the memory.
const LINE_LIMIT: u64 = 16 * 1024 * 1024;

/// The socket `$NIRI_SOCKET` names when niri answers on it: `None` when the variable is unset or
/// empty, or nothing listens (a user manager that outlives a niri session keeps the variable).
/// Blocks as [`is_live`] does.
#[must_use]
pub fn socket_from_environment() -> Option<PathBuf> {
    live_socket(std::env::var_os("NIRI_SOCKET"))
}

/// The socket the variable's `value` names when niri answers on it.
fn live_socket(value: Option<OsString>) -> Option<PathBuf> {
    socket_from_variable(value).filter(|path| is_live(path))
}

fn socket_from_variable(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Whether a niri listens on `socket`: it is a socket, and a connection to it isn't refused.
/// Blocks on a file system read and a connection, which it gives up waiting for after 200 ms.
#[must_use]
pub fn is_live(socket: &Path) -> bool {
    std::fs::metadata(socket).is_ok_and(|metadata| metadata.file_type().is_socket())
        && accepts_connections(socket)
}

/// Whether something listens. A connect that waits (a full backlog of a busy owner) counts as
/// listening, and ends on its own thread.
fn accepts_connections(socket: &Path) -> bool {
    let (sender, receiver) = std::sync::mpsc::channel();
    let path = socket.to_owned();
    std::thread::spawn(move || {
        // the receiver is gone when the wait ran out
        let _gone = sender.send(std::os::unix::net::UnixStream::connect(path).is_ok());
    });
    receiver
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or(true)
}

async fn connect(path: &Path) -> Result<UnixStream, Error> {
    UnixStream::connect(path)
        .await
        .map_err(|source| Error::Connect {
            path: path.to_owned(),
            source,
        })
}

/// A connection that takes requests.
#[derive(Debug)]
pub(crate) struct Requests {
    stream: BufReader<UnixStream>,
}

impl Requests {
    pub(crate) async fn connect(path: &Path) -> Result<Self, Error> {
        Ok(Self::over(connect(path).await?))
    }

    pub(crate) fn over(stream: UnixStream) -> Self {
        Self {
            stream: BufReader::new(stream),
        }
    }

    /// Sends `request`, one line of JSON, and returns the reply line.
    pub(crate) async fn call(&mut self, request: &str) -> Result<Vec<u8>, Error> {
        let exchange = async {
            let mut line = Vec::with_capacity(request.len().saturating_add(1));
            line.extend_from_slice(request.as_bytes());
            line.push(b'\n');
            self.stream
                .get_mut()
                .write_all(&line)
                .await
                .map_err(Error::Write)?;
            let mut reply = Vec::new();
            let read = (&mut self.stream)
                .take(LINE_LIMIT)
                .read_until(b'\n', &mut reply)
                .await
                .map_err(Error::Read)?;
            match (read, reply.last()) {
                (0, _) => Err(Error::Closed),
                (_, Some(b'\n')) => Ok(reply),
                _ => Err(Error::Read(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a reply without an end",
                ))),
            }
        };
        timeout(REQUEST_TIMEOUT, exchange)
            .await
            .unwrap_or_else(|_elapsed| {
                Err(Error::Timeout {
                    request: request.to_owned(),
                    after: REQUEST_TIMEOUT,
                })
            })
    }
}

/// The connection that streams events.
#[derive(Debug)]
pub(crate) struct Events {
    stream: UnixStream,
    lines: Lines,
    /// niri closed the connection after the lines that are still to be returned.
    closed: bool,
}

impl Events {
    /// Connects and asks for the stream, which starts with the reply to the request and the whole
    /// current state.
    pub(crate) async fn connect(path: &Path) -> Result<Self, Error> {
        let mut stream = connect(path).await?;
        stream
            .write_all(b"\"EventStream\"\n")
            .await
            .map_err(Error::Write)?;
        Ok(Self::over(stream))
    }

    /// A connection over `stream`, for a test that holds the other end.
    pub(crate) fn over(stream: UnixStream) -> Self {
        Self {
            stream,
            lines: Lines::default(),
            closed: false,
        }
    }

    /// The lines that arrived together, for a source that polls: `Pending` registers the waker
    /// with the socket. It takes the first and then what is already received, so a burst of
    /// events is read once.
    pub(crate) fn poll_batch(&mut self, cx: &mut Context<'_>) -> Poll<Result<Vec<String>, Error>> {
        loop {
            if self.closed {
                return Poll::Ready(Err(Error::Closed));
            }
            if let Err(error) = ready!(self.stream.poll_read_ready(cx)) {
                return Poll::Ready(Err(Error::Read(error)));
            }
            let mut received = false;
            loop {
                match self.stream.try_read_buf(self.lines.buffer()) {
                    Ok(0) => {
                        self.closed = true;
                        break;
                    }
                    Ok(_) => received = true,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => return Poll::Ready(Err(Error::Read(error))),
                }
            }
            let lines = self.lines.take();
            if !lines.is_empty() {
                return Poll::Ready(Ok(lines));
            }
            if self.closed && !received {
                return Poll::Ready(Err(Error::Closed));
            }
        }
    }
}

/// Bytes received from the event socket, cut into lines. A read may end in the middle of one.
#[derive(Debug, Default)]
struct Lines {
    pending: Vec<u8>,
    /// The rest of a line longer than [`LINE_LIMIT`] is being dropped.
    skipping: bool,
}

impl Lines {
    /// The buffer a read appends to.
    fn buffer(&mut self) -> &mut Vec<u8> {
        &mut self.pending
    }

    /// Takes the complete lines out of what was received, leaving a partial one for the next read.
    /// Bytes that aren't UTF-8 are replaced.
    fn take(&mut self) -> Vec<String> {
        let limit = usize::try_from(LINE_LIMIT).unwrap_or(usize::MAX);
        if self.skipping {
            let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') else {
                self.pending.clear();
                return Vec::new();
            };
            self.pending.drain(..=end);
            self.skipping = false;
        }
        let Some(end) = self.pending.iter().rposition(|byte| *byte == b'\n') else {
            if self.pending.len() > limit {
                self.pending.clear();
                self.skipping = true;
            }
            return Vec::new();
        };
        let rest = self.pending.split_off(end.saturating_add(1));
        let complete = std::mem::replace(&mut self.pending, rest);
        String::from_utf8_lossy(&complete)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

impl PollNext for Events {
    type Item = Result<Vec<String>, Error>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_batch(cx).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use atria_core::{Recover, Recovery};
    use std::assert_matches;
    use tempfile::TempDir;
    use tokio::net::UnixListener;

    use super::*;

    #[test]
    fn the_socket_of_the_environment_is_the_live_one() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("niri.sock");
        let named = |path: &Path| live_socket(Some(path.as_os_str().to_owned()));
        assert_eq!(named(&path), None, "no file");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert_eq!(named(&path), Some(path.clone()));
        drop(listener);
        assert_eq!(named(&path), None, "a socket nobody listens on");
        assert_eq!(live_socket(Some("".into())), None);
        assert_eq!(live_socket(None), None);
    }

    #[test]
    fn the_socket_of_the_environment_is_the_variable_unless_it_is_empty() {
        assert_eq!(
            socket_from_variable(Some("/run/user/1000/niri.sock".into())),
            Some(PathBuf::from("/run/user/1000/niri.sock"))
        );
        assert_eq!(socket_from_variable(Some("".into())), None);
        assert_eq!(socket_from_variable(None), None);
    }

    #[test]
    fn a_socket_is_live_while_something_listens() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("niri.sock");
        assert!(!is_live(&path), "no file");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(is_live(&path));
        drop(listener);
        assert!(!is_live(&path), "a socket nobody listens on is left behind");
        std::fs::write(path.with_extension("txt"), "").unwrap();
        assert!(!is_live(&path.with_extension("txt")), "not a socket");
    }

    #[tokio::test]
    async fn a_missing_socket_is_a_connect_error_until_niri_returns() {
        let dir = TempDir::new().unwrap();
        let error = Requests::connect(&dir.path().join("niri.sock"))
            .await
            .unwrap_err();
        assert_matches!(&error, Error::Connect { source, .. } if source.kind() == io::ErrorKind::NotFound);
        assert_eq!(error.recovery(), Recovery::Unavailable);
    }

    #[tokio::test]
    async fn a_socket_left_behind_is_a_connect_error_to_retry() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("niri.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let error = Requests::connect(&path).await.unwrap_err();
        assert_matches!(&error, Error::Connect { source, .. } if source.kind() == io::ErrorKind::ConnectionRefused);
        assert_eq!(error.recovery(), Recovery::Retry);
    }

    #[tokio::test]
    async fn a_connection_takes_several_requests_a_line_each() {
        let (client, mut niri) = UnixStream::pair().unwrap();
        let mut requests = Requests::over(client);
        let exchange = tokio::spawn(async move {
            let mut received = Vec::new();
            let mut buffer = vec![0; 64];
            let length = niri.read(&mut buffer).await.unwrap();
            received.extend_from_slice(&buffer[..length]);
            niri.write_all(b"{\"Ok\":1}\n").await.unwrap();
            let length = niri.read(&mut buffer).await.unwrap();
            received.extend_from_slice(&buffer[..length]);
            // a reply in two pieces
            niri.write_all(b"{\"Ok\":").await.unwrap();
            tokio::task::yield_now().await;
            niri.write_all(b"2}\n").await.unwrap();
            received
        });
        assert_eq!(requests.call("\"Version\"").await.unwrap(), b"{\"Ok\":1}\n");
        assert_eq!(requests.call("\"Outputs\"").await.unwrap(), b"{\"Ok\":2}\n");
        assert_eq!(exchange.await.unwrap(), b"\"Version\"\n\"Outputs\"\n");
    }

    #[tokio::test]
    async fn a_connection_that_closes_before_the_reply_ends_the_call() {
        for reply in [&b"{\"Ok\":"[..], b""] {
            let (client, mut niri) = UnixStream::pair().unwrap();
            let mut requests = Requests::over(client);
            let served = tokio::spawn(async move {
                let mut buffer = vec![0; 64];
                let length = niri.read(&mut buffer).await.unwrap();
                assert!(length > 0);
                niri.write_all(reply).await.unwrap();
            });
            assert_matches!(
                requests.call("\"Version\"").await,
                Err(Error::Read(_) | Error::Closed)
            );
            served.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_is_never_answered_times_out_and_is_retried() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("niri.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let _silent = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let mut requests = Requests::connect(&path).await.unwrap();
        let error = requests.call("\"Version\"").await.unwrap_err();
        assert_matches!(error, Error::Timeout { .. });
        assert_eq!(error.recovery(), Recovery::Retry);
    }

    async fn next_batch(events: &mut Events) -> Result<Vec<String>, Error> {
        std::future::poll_fn(|cx| events.poll_batch(cx)).await
    }

    fn event_pair() -> (Events, UnixStream) {
        let (client, server) = UnixStream::pair().unwrap();
        (Events::over(client), server)
    }

    #[tokio::test]
    async fn the_stream_is_asked_for_by_name() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("niri.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let _events = Events::connect(&path).await.unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        let mut received = vec![0; 64];
        let length = server.read(&mut received).await.unwrap();
        assert_eq!(&received[..length], b"\"EventStream\"\n");
    }

    #[tokio::test]
    async fn lines_written_together_come_back_together() {
        let (mut events, mut server) = event_pair();
        server
            .write_all(b"{\"Ok\":\"Handled\"}\n{\"WindowClosed\":{\"id\":2}}\n")
            .await
            .unwrap();
        assert_eq!(
            next_batch(&mut events).await.unwrap(),
            [r#"{"Ok":"Handled"}"#, r#"{"WindowClosed":{"id":2}}"#]
        );
    }

    #[tokio::test]
    async fn a_partial_line_waits_for_the_rest() {
        let (mut events, mut server) = event_pair();
        server.write_all(b"{\"a\":1}\n{\"b\"").await.unwrap();
        assert_eq!(next_batch(&mut events).await.unwrap(), [r#"{"a":1}"#]);
        server.write_all(b":2}\n").await.unwrap();
        assert_eq!(next_batch(&mut events).await.unwrap(), [r#"{"b":2}"#]);
    }

    #[tokio::test]
    async fn the_lines_before_a_hang_up_are_returned_then_it_is_an_error() {
        let (mut events, mut server) = event_pair();
        server.write_all(b"{\"a\":1}\n").await.unwrap();
        drop(server);
        assert_eq!(next_batch(&mut events).await.unwrap(), [r#"{"a":1}"#]);
        let error = next_batch(&mut events).await.unwrap_err();
        assert_matches!(error, Error::Closed);
        assert_eq!(error.recovery(), Recovery::Retry);
    }

    #[test]
    fn a_line_that_never_ends_is_dropped_not_kept() {
        let mut lines = Lines::default();
        let chunk = 1024 * 1024;
        for _ in 0..40 {
            lines.buffer().extend(std::iter::repeat_n(b'a', chunk));
            assert_eq!(lines.take(), Vec::<String>::new());
            assert!(lines.buffer().len() <= 17 * chunk);
        }
        lines.buffer().extend_from_slice(b"aaa\n{\"b\":2}\n");
        assert_eq!(lines.take(), [r#"{"b":2}"#]);
    }
}
