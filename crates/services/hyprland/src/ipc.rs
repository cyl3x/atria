//! Hyprland's two sockets on tokio. `.socket.sock` takes one request per connection: the request
//! is written, Hyprland answers and closes. `.socket2.sock` is a stream of event lines for as long
//! as the connection lasts.

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout;

use atria_core::actor::PollNext;

use crate::Error;
use crate::events::Lines;

/// Hyprland drops a request it hasn't answered in 5 seconds itself; a reply this late means it is
/// stuck, and a run that waited longer would show a state nobody refreshes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// More than any list of windows, so a reply that doesn't end can't fill the memory.
const REPLY_LIMIT: u64 = 16 * 1024 * 1024;

/// Where Hyprland's sockets are. Explicit, so that a test can't reach the real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sockets {
    /// `.socket.sock`: requests, one per connection.
    pub requests: PathBuf,
    /// `.socket2.sock`: the event stream.
    pub events: PathBuf,
}

impl Sockets {
    /// The sockets of the instance in `directory`, which is
    /// `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE`.
    #[must_use]
    pub fn in_dir(directory: &Path) -> Self {
        Self {
            requests: directory.join(".socket.sock"),
            events: directory.join(".socket2.sock"),
        }
    }

    /// The sockets of the Hyprland that `HYPRLAND_INSTANCE_SIGNATURE` names, when that instance
    /// lives: `None` when the variable is unset or empty, or the instance is gone. A user manager
    /// that outlives a Hyprland session keeps the variable for the sessions after it, which a
    /// sway session must not take for Hyprland's. Hyprland keeps its sockets in
    /// `$XDG_RUNTIME_DIR` since 0.40; `None` without it too, since Hyprland can't run without it.
    /// Blocks as [`is_live`](Self::is_live) does.
    #[must_use]
    pub fn from_environment() -> Option<Self> {
        Self::from_variables(
            std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE"),
            std::env::var_os("XDG_RUNTIME_DIR"),
        )
        .filter(Self::is_live)
    }

    /// Whether an instance is behind the sockets: the event socket exists and the process in the
    /// instance's lock file runs. Blocks on file system reads. A process id that `/proc` doesn't
    /// list (a dead instance, or one in another PID namespace such as a container's) falls back to
    /// a connection: refused at once for a socket nobody listens on, else waited for up to 200 ms,
    /// after which it counts as live.
    #[must_use]
    pub fn is_live(&self) -> bool {
        let is_socket =
            std::fs::metadata(&self.events).is_ok_and(|metadata| metadata.file_type().is_socket());
        if !is_socket {
            return false;
        }
        let Some(directory) = self.events.parent() else {
            return false;
        };
        // the lock holds the process id on its first line; without one the socket decides
        std::fs::read_to_string(directory.join("hyprland.lock")).map_or(true, |lock| {
            lock.lines()
                .next()
                .and_then(|line| line.trim().parse::<u32>().ok())
                .is_none_or(|pid| {
                    Path::new("/proc").join(pid.to_string()).exists() || self.accepts_connections()
                })
        })
    }

    /// Whether something listens on the event socket. A connect that waits (a full backlog of a
    /// busy owner) counts as listening, and ends on its own thread.
    fn accepts_connections(&self) -> bool {
        let (sender, receiver) = std::sync::mpsc::channel();
        let path = self.events.clone();
        std::thread::spawn(move || {
            // the receiver is gone when the wait ran out
            let _gone = sender.send(std::os::unix::net::UnixStream::connect(path).is_ok());
        });
        receiver
            .recv_timeout(Duration::from_millis(200))
            .unwrap_or(true)
    }

    fn from_variables(signature: Option<OsString>, runtime: Option<OsString>) -> Option<Self> {
        let signature = signature.filter(|value| !value.is_empty())?;
        let runtime = runtime.filter(|value| !value.is_empty())?;
        Some(Self::in_dir(
            &Path::new(&runtime).join("hypr").join(signature),
        ))
    }
}

async fn connect(path: &Path) -> Result<UnixStream, Error> {
    UnixStream::connect(path)
        .await
        .map_err(|source| Error::Connect {
            path: path.to_owned(),
            source,
        })
}

/// Sends `request` on a new connection to the request socket and returns the reply.
pub(crate) async fn request(path: &Path, request: &str) -> Result<Vec<u8>, Error> {
    let exchange = async {
        let mut stream = connect(path).await?;
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(Error::Write)?;
        let mut reply = Vec::new();
        (&mut stream)
            .take(REPLY_LIMIT)
            .read_to_end(&mut reply)
            .await
            .map_err(Error::Read)?;
        Ok(reply)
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

/// The persistent connection to the event socket.
#[derive(Debug)]
pub(crate) struct Events {
    stream: UnixStream,
    lines: Lines,
    /// Hyprland closed the connection after the lines that are still to be returned.
    closed: bool,
}

impl Events {
    pub(crate) async fn connect(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            stream: connect(path).await?,
            lines: Lines::default(),
            closed: false,
        })
    }

    /// A connection over `stream`, for a test that holds the other end.
    #[cfg(test)]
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
    fn the_sockets_are_the_two_files_of_the_instance_directory() {
        let sockets = Sockets::in_dir(Path::new("/run/user/1000/hypr/abc_1_2"));
        assert_eq!(
            sockets.requests,
            Path::new("/run/user/1000/hypr/abc_1_2/.socket.sock")
        );
        assert_eq!(
            sockets.events,
            Path::new("/run/user/1000/hypr/abc_1_2/.socket2.sock")
        );
    }

    #[test]
    fn the_sockets_of_the_environment_need_both_variables_and_a_signature_that_is_set() {
        let from = |signature: Option<&str>, runtime: Option<&str>| {
            Sockets::from_variables(signature.map(Into::into), runtime.map(Into::into))
        };
        assert_eq!(
            from(Some("abc_1_2"), Some("/run/user/1000")),
            Some(Sockets::in_dir(Path::new("/run/user/1000/hypr/abc_1_2")))
        );
        assert_eq!(from(None, Some("/run/user/1000")), None);
        assert_eq!(from(Some(""), Some("/run/user/1000")), None);
        assert_eq!(from(Some("abc_1_2"), None), None);
        assert_eq!(from(Some("abc_1_2"), Some("")), None);
    }

    /// An instance directory with an event socket, and a lock naming `pid` when given.
    fn instance(pid: Option<u32>) -> (TempDir, Sockets, std::os::unix::net::UnixListener) {
        let dir = TempDir::new().unwrap();
        let sockets = Sockets::in_dir(dir.path());
        let listener = std::os::unix::net::UnixListener::bind(&sockets.events).unwrap();
        if let Some(pid) = pid {
            std::fs::write(
                dir.path().join("hyprland.lock"),
                format!("{pid}\nwayland-1\n"),
            )
            .unwrap();
        }
        (dir, sockets, listener)
    }

    #[test]
    fn an_instance_is_live_while_its_socket_exists_and_its_process_runs() {
        let (_dir, sockets, _listener) = instance(Some(std::process::id()));
        assert!(sockets.is_live());
        let (_dir, sockets, _listener) = instance(None);
        assert!(sockets.is_live(), "without a lock file the socket decides");
    }

    #[test]
    fn an_instance_in_another_pid_namespace_is_live_while_its_socket_listens() {
        let (_dir, sockets, _listener) = instance(Some(u32::MAX));
        assert!(
            sockets.is_live(),
            "no such process here, but the socket answers"
        );
    }

    #[test]
    fn a_stale_signature_is_no_instance() {
        let (_dir, sockets, listener) = instance(Some(u32::MAX));
        drop(listener);
        assert!(!sockets.is_live(), "the process in the lock is gone");
        let dir = TempDir::new().unwrap();
        assert!(
            !Sockets::in_dir(dir.path()).is_live(),
            "the instance directory has no socket"
        );
        assert!(!Sockets::in_dir(&dir.path().join("gone")).is_live());
    }

    #[tokio::test]
    async fn a_missing_socket_is_a_connect_error_until_the_backend_returns() {
        let dir = TempDir::new().unwrap();
        let error = request(&dir.path().join(".socket.sock"), "j/version")
            .await
            .unwrap_err();
        assert_matches!(&error, Error::Connect { source, .. } if source.kind() == io::ErrorKind::NotFound);
        assert_eq!(error.recovery(), Recovery::Unavailable);
    }

    #[tokio::test]
    async fn a_socket_left_behind_is_a_connect_error_to_retry() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".socket.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let error = request(&path, "j/version").await.unwrap_err();
        assert_matches!(&error, Error::Connect { source, .. } if source.kind() == io::ErrorKind::ConnectionRefused);
        assert_eq!(error.recovery(), Recovery::Retry);
    }

    #[tokio::test]
    async fn a_request_is_written_whole_and_the_reply_is_read_until_the_connection_closes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".socket.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = vec![0; 64];
            let length = stream.read(&mut received).await.unwrap();
            received.truncate(length);
            stream.write_all(b"[1,").await.unwrap();
            stream.write_all(b"2]").await.unwrap();
            received
        });
        assert_eq!(request(&path, "j/clients").await.unwrap(), b"[1,2]");
        assert_eq!(server.await.unwrap(), b"j/clients");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_is_never_answered_times_out_and_is_retried() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".socket.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let _silent = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let error = request(&path, "j/clients").await.unwrap_err();
        assert_matches!(error, Error::Timeout { .. });
        assert_eq!(error.recovery(), Recovery::Retry);
    }

    async fn next_batch(events: &mut Events) -> Result<Vec<String>, Error> {
        std::future::poll_fn(|cx| events.poll_batch(cx)).await
    }

    async fn event_pair() -> (TempDir, Events, UnixStream) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".socket2.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let events = Events::connect(&path).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        (dir, events, server)
    }

    #[tokio::test]
    async fn lines_written_together_come_back_together() {
        let (_dir, mut events, mut server) = event_pair().await;
        server
            .write_all(b"workspacev2>>1,1\nactivewindowv2>>ff\nopenwindow>>ff,1,a,b\n")
            .await
            .unwrap();
        assert_eq!(
            next_batch(&mut events).await.unwrap(),
            [
                "workspacev2>>1,1",
                "activewindowv2>>ff",
                "openwindow>>ff,1,a,b"
            ]
        );
    }

    #[tokio::test]
    async fn a_partial_line_waits_for_the_rest() {
        let (_dir, mut events, mut server) = event_pair().await;
        server
            .write_all(b"workspacev2>>1,1\nactivewin")
            .await
            .unwrap();
        assert_eq!(next_batch(&mut events).await.unwrap(), ["workspacev2>>1,1"]);
        server.write_all(b"dowv2>>ff\n").await.unwrap();
        assert_eq!(
            next_batch(&mut events).await.unwrap(),
            ["activewindowv2>>ff"]
        );
    }

    #[tokio::test]
    async fn the_lines_before_a_hang_up_are_returned_then_it_is_an_error() {
        let (_dir, mut events, mut server) = event_pair().await;
        server.write_all(b"fullscreen>>1\n").await.unwrap();
        drop(server);
        // whichever read sees the close, the line still comes first
        assert_eq!(next_batch(&mut events).await.unwrap(), ["fullscreen>>1"]);
        let error = next_batch(&mut events).await.unwrap_err();
        assert_matches!(error, Error::Closed);
        assert_eq!(error.recovery(), Recovery::Retry);
    }
}
