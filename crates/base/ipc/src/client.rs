//! The client: what `atria msg` sends with. Plain blocking I/O, without a runtime.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::{Endpoint, Error, Request, Response};

/// How long [`send`] waits for the shell's response.
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// Sends `request` to the shell on the display in `WAYLAND_DISPLAY` and returns its response,
/// waiting at most 5 s for it.
///
/// Blocks the calling thread: for the `atria msg` CLI, never for the services runtime or the
/// UI thread.
///
/// # Errors
///
/// [`Error::NotRunning`] when no instance listens on the display, [`Error::NoRuntimeDir`] when
/// there's no place to look for one, [`Error::Connect`] when connecting fails otherwise,
/// [`Error::Exchange`] when sending or receiving fails, [`Error::TimedOut`] when the response
/// doesn't come in time, and
/// [`Error::Malformed`] when the response isn't one.
pub fn send(request: &Request) -> Result<Response, Error> {
    exchange(
        &Endpoint::from_env().ok_or(Error::NoRuntimeDir)?,
        request,
        ANSWER_WITHIN,
        Some(ANSWER_WITHIN),
    )
}

/// As [`send`], for a [`Request::Call`] with `wait`: a handler that answers later makes the shell
/// send [`Response::Pending`], and the response after it is waited for at most `deferred_within`
/// (`None`: as long as it takes). Only the answer to the call itself is limited to 5 s.
///
/// Blocks the calling thread, as [`send`] does.
///
/// # Errors
///
/// As [`send`].
pub fn send_waiting(
    request: &Request,
    deferred_within: Option<Duration>,
) -> Result<Response, Error> {
    exchange(
        &Endpoint::from_env().ok_or(Error::NoRuntimeDir)?,
        request,
        ANSWER_WITHIN,
        deferred_within,
    )
}

/// As [`send_waiting`] on `endpoint`, with `answer_within` for the answer to the call itself.
/// Public for tests, which talk to a server of their own.
///
/// # Errors
///
/// As [`send`].
pub fn exchange(
    endpoint: &Endpoint,
    request: &Request,
    answer_within: Duration,
    deferred_within: Option<Duration>,
) -> Result<Response, Error> {
    let socket = endpoint.socket();
    let mut stream = match UnixStream::connect(&socket) {
        Ok(stream) => stream,
        // no socket, or one that a crashed instance left
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(Error::NotRunning {
                display: endpoint.display.clone(),
                socket,
            });
        }
        Err(source) => {
            return Err(Error::Connect {
                path: socket,
                source,
            });
        }
    };
    let failed = |source| Error::Exchange { source };
    stream.write_all(&request.to_line()).map_err(failed)?;
    let mut reader = BufReader::new(&stream);
    let mut within = Some(answer_within);
    loop {
        reader.get_ref().set_read_timeout(within).map_err(failed)?;
        let mut line = Vec::new();
        reader
            .read_until(b'\n', &mut line)
            .map_err(|source| match source.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Error::TimedOut {
                    after: within.unwrap_or_default(),
                },
                _ => failed(source),
            })?;
        if line.is_empty() {
            return Err(failed(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the shell closed the connection without answering",
            )));
        }
        match Response::from_line(&line) {
            Ok(Response::Pending) => within = deferred_within,
            Ok(response) => return Ok(response),
            Err(source) => return Err(Error::Malformed { source }),
        }
    }
}

/// The directory of the shell on `WAYLAND_DISPLAY`, `$XDG_RUNTIME_DIR/atria/<display>/`, where
/// its services keep their sockets and markers (the lock's marker, pinentry's socket).
///
/// # Errors
///
/// [`Error::NoRuntimeDir`] when there's no place to put it.
pub fn runtime_dir() -> Result<std::path::PathBuf, Error> {
    atria_core::runtime_dir::display_dir_from_env().ok_or(Error::NoRuntimeDir)
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::os::unix::net::UnixListener;
    use std::thread;

    use super::*;

    /// A shell that reads the request, sends `replies`, then stays silent until the client leaves.
    fn silent_shell(
        replies: &'static [u8],
    ) -> (tempfile::TempDir, Endpoint, thread::JoinHandle<()>) {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = Endpoint::new(Some(dir.path().into()), Some("test-0".into())).unwrap();
        std::fs::create_dir_all(endpoint.dir()).unwrap();
        let listener = UnixListener::bind(endpoint.socket()).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(replies).unwrap();
            // reads until the client closes, so the silence lasts as long as the client waits
            let mut rest = Vec::new();
            drop(stream.read_to_end(&mut rest));
        });
        (dir, endpoint, server)
    }

    #[test]
    fn a_missing_answer_is_a_typed_timeout_with_the_limit_that_applied() {
        let (_dir, endpoint, server) = silent_shell(b"");
        let error = exchange(
            &endpoint,
            &Request::Version,
            Duration::from_millis(100),
            None,
        )
        .unwrap_err();
        assert!(
            matches!(error, Error::TimedOut { after } if after == Duration::from_millis(100)),
            "{error:?}"
        );
        assert_eq!(error.to_string(), "no answer within 0.1 s");
        server.join().unwrap();

        let (_dir, endpoint, server) = silent_shell(b"{\"status\":\"pending\"}\n");
        let error = exchange(
            &endpoint,
            &Request::Version,
            Duration::from_secs(5),
            Some(Duration::from_millis(150)),
        )
        .unwrap_err();
        assert!(
            matches!(error, Error::TimedOut { after } if after == Duration::from_millis(150)),
            "{error:?}"
        );
        server.join().unwrap();
    }

    #[test]
    fn no_listener_is_not_running_and_any_other_connect_failure_is_a_connect_error() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = Endpoint::new(Some(dir.path().into()), Some("test-0".into())).unwrap();
        let ask = |endpoint: &Endpoint| {
            exchange(endpoint, &Request::Version, Duration::from_secs(1), None)
        };
        assert!(
            matches!(ask(&endpoint), Err(Error::NotRunning { .. })),
            "no socket"
        );

        // a socket file a crashed instance left
        std::fs::create_dir_all(endpoint.dir()).unwrap();
        drop(UnixListener::bind(endpoint.socket()).unwrap());
        assert!(
            matches!(ask(&endpoint), Err(Error::NotRunning { .. })),
            "no listener"
        );

        // a path longer than a socket address holds
        let long = Endpoint::new(Some(dir.path().into()), Some("d".repeat(200).into())).unwrap();
        assert!(matches!(ask(&long), Err(Error::Connect { .. })));
    }

    #[test]
    fn the_lock_file_is_next_to_the_socket() {
        let endpoint = Endpoint::new(Some("/run/user/1".into()), Some("test-0".into())).unwrap();
        assert_eq!(endpoint.lock(), endpoint.dir().join("ipc.lock"));
        assert_ne!(endpoint.lock(), endpoint.socket());
    }
}
