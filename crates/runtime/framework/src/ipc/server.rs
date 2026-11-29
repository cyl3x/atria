//! The server: accepts connections on the services runtime and hands each request to the UI
//! thread.

use std::fs;
use std::io;
use std::time::Duration;

use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::{UnixListener, UnixStream};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use atria_ipc::{Endpoint, ErrorCode, MAX_LINE, Request, Response};

use super::claim::Claim;
use crate::Error;

/// How long the server waits after accepting failed: it fails when the process runs out of file
/// descriptors, and trying again at once would spin.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

/// A request on its way to the UI thread, with the way back to its client.
#[derive(Debug)]
pub struct Incoming {
    /// What the client asks for.
    pub request: Request,
    /// Where the response goes, now or later (see [`Reply::defer`]). Dropping it unanswered sends
    /// the client an error.
    pub reply: Reply,
}

/// The way back to the client of one [`Incoming`] request.
#[derive(Debug)]
pub struct Reply {
    response: oneshot::Sender<Response>,
    deferred: oneshot::Sender<()>,
    gone: oneshot::Receiver<()>,
}

impl Reply {
    /// Sends `response` to the client. A client that has left by then, or a server that has
    /// stopped, misses it: that's logged at `debug` and isn't an error.
    pub fn send(self, response: Response) {
        send(self.response, response);
    }

    /// Says that the answer comes later, and splits the reply: [`Pending::send`] answers, and
    /// [`Gone::wait`] ends when the client has left (or the request is over for another reason),
    /// so the answer is no longer wanted.
    ///
    /// A client that asked to wait (`wait` in the call) hears `pending` now and waits for the
    /// answer without a time limit of the shell's; any other client keeps its own timeout.
    #[must_use]
    pub fn defer(self) -> (Pending, Gone) {
        // the server reads it while it waits for the response; a server that stopped doesn't
        let _stopped = self.deferred.send(());
        (Pending(self.response), Gone(self.gone))
    }
}

/// The answer to a deferred request, which can be sent from any later event.
#[derive(Debug)]
pub struct Pending(oneshot::Sender<Response>);

impl Pending {
    /// An answer that goes to the returned receiver instead of a client, for code that tests what
    /// answers deferred calls.
    #[must_use]
    pub fn detached() -> (Self, oneshot::Receiver<Response>) {
        let (sender, receiver) = oneshot::channel();
        (Self(sender), receiver)
    }

    /// Sends `response` to the client, with the same leniency as [`Reply::send`].
    pub fn send(self, response: Response) {
        send(self.0, response);
    }
}

/// Resolves when the client of a deferred request has left, or the request ended.
#[derive(Debug)]
pub struct Gone(oneshot::Receiver<()>);

impl Gone {
    /// Waits for the client to leave. Nothing is ever sent on the channel: it ends when the
    /// server stops waiting for the answer, whatever the reason.
    pub async fn wait(self) {
        // an Err is the server dropping its end, which is what this waits for
        let _gone = self.0.await;
    }
}

fn send(sender: oneshot::Sender<Response>, response: Response) {
    if sender.send(response).is_err() {
        debug!("the IPC client left before its response");
    }
}

/// Serves the IPC socket of the display in `WAYLAND_DISPLAY` on `runtime` until `token` is
/// cancelled, sending each request to `requests` and its response back to the client.
///
/// Call it once at startup, on the UI thread, before the config's windows are shown: it takes the
/// display's lock and binds the socket before it returns, so a second instance fails here, and a
/// socket that a crashed instance left is replaced. The receiving end of `requests` belongs to the
/// UI thread, which answers each [`Incoming`] through its [`Reply`]. Each connection waits
/// for the response to its request before it reads the next one.
///
/// Serving ends when `token` is cancelled or the task is dropped with `runtime`; either way, the
/// socket and the lock file are removed.
///
/// # Errors
///
/// [`Error::AlreadyRunning`] when another instance holds the display's lock. When there's no
/// place for the socket ([`Error::NoRuntimeDir`], [`Error::CreateDir`]), or locking
/// ([`Error::Lock`]) or binding ([`Error::Listen`]) fails, nothing is served.
pub fn start(
    runtime: &Handle,
    token: CancellationToken,
    requests: mpsc::Sender<Incoming>,
) -> Result<(), Error> {
    let endpoint = Endpoint::from_env().ok_or(Error::NoRuntimeDir)?;
    let server = {
        let _context = runtime.enter();
        Server::bind(&endpoint)?
    };
    info!(socket = %endpoint.socket().display(), "IPC ready");
    runtime.spawn(server.run(token, requests));
    Ok(())
}

/// The socket, bound, and the lock that makes it this instance's.
#[derive(Debug)]
pub(crate) struct Server {
    listener: UnixListener,
    claim: Claim,
}

impl Server {
    /// Takes the display's lock and listens on its socket, replacing one that a crashed instance
    /// left. Must run in the context of a tokio runtime with IO enabled: tokio panics otherwise.
    pub(crate) fn bind(endpoint: &Endpoint) -> Result<Self, Error> {
        let claim = Claim::take(endpoint)?;
        let socket = endpoint.socket();
        let failed = |source| Error::Listen {
            path: endpoint.socket(),
            source,
        };
        // with the lock held, a socket here is one that a crashed instance left
        match fs::remove_file(&socket) {
            Ok(()) => debug!("replaced a stale IPC socket"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(failed(source)),
        }
        let listener = UnixListener::bind(&socket).map_err(failed)?;
        Ok(Self { listener, claim })
    }

    /// Accepts connections until `token` is cancelled, then closes them.
    pub(crate) async fn run(self, token: CancellationToken, requests: mpsc::Sender<Incoming>) {
        // removes the socket and the lock file when the run ends or its task is dropped
        let Self {
            listener,
            claim: _claim,
        } = self;
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                () = token.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _address)) => {
                        connections.spawn(serve(stream, requests.clone()));
                    }
                    Err(error) => {
                        warn!(
                            error = &error as &dyn std::error::Error,
                            "accepting an IPC connection failed",
                        );
                        if token.run_until_cancelled(sleep(ACCEPT_PAUSE)).await.is_none() {
                            break;
                        }
                    }
                },
                Some(joined) = connections.join_next() => {
                    if let Err(error) = joined
                        && error.is_panic()
                    {
                        error!(
                            error = &error as &dyn std::error::Error,
                            "an IPC connection panicked",
                        );
                    }
                }
            }
        }
        connections.shutdown().await;
    }
}

/// Answers the requests on one connection, in order, until the client closes it.
async fn serve(mut stream: UnixStream, requests: mpsc::Sender<Incoming>) {
    let (read, mut write) = stream.split();
    let mut read = BufReader::new(read);
    let mut line = Vec::new();
    loop {
        let response = match read_line(&mut read, &mut line).await {
            Ok(Line::Complete) => match answer(&line, &requests, &mut read, &mut write).await {
                Some(response) => response,
                None => return,
            },
            Ok(Line::TooLong) => Response::error(
                ErrorCode::Malformed,
                format!("malformed request: longer than {MAX_LINE} bytes"),
            ),
            Ok(Line::End) => return,
            Err(error) => {
                debug!(
                    error = &error as &dyn std::error::Error,
                    "reading from an IPC client"
                );
                return;
            }
        };
        if let Err(error) = write.write_all(&response.to_line()).await {
            debug!(
                error = &error as &dyn std::error::Error,
                "writing to an IPC client"
            );
            return;
        }
    }
}

/// The response to the request in `line`; `None` when the client left while the answer was
/// deferred, which ends the connection.
async fn answer(
    line: &[u8],
    requests: &mpsc::Sender<Incoming>,
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
) -> Option<Response> {
    let request = match Request::from_line(line) {
        Ok(request) => request,
        Err(error) => return Some(Request::rejection(line, &error)),
    };
    debug!(?request, "IPC request");
    let waits = matches!(request, Request::Call { wait: true, .. });
    let (response_sender, mut response) = oneshot::channel();
    let (deferred_sender, mut deferred) = oneshot::channel();
    // dropped when this function returns, which is what `Gone` waits for
    let (_gone_sender, gone) = oneshot::channel::<()>();
    let reply = Reply {
        response: response_sender,
        deferred: deferred_sender,
        gone,
    };
    if requests.send(Incoming { request, reply }).await.is_err() {
        return Some(Response::error(
            ErrorCode::Stopping,
            "the shell is stopping",
        ));
    }
    let dropped = |_| {
        Response::error(
            ErrorCode::Stopping,
            "the shell dropped the request without answering",
        )
    };
    tokio::select! {
        response = &mut response => return Some(response.unwrap_or_else(dropped)),
        Ok(()) = &mut deferred => {}
    }
    if waits && write.write_all(&Response::Pending.to_line()).await.is_err() {
        return None;
    }
    tokio::select! {
        response = response => Some(response.unwrap_or_else(dropped)),
        () = client_left(read) => {
            debug!("the IPC client left while its call was deferred");
            None
        }
    }
}

/// Ends when the client closes its end. A byte that arrives is the next request, which waits
/// its turn: this never ends then.
async fn client_left(read: &mut (impl AsyncBufRead + Unpin)) {
    match read.fill_buf().await {
        Ok([]) | Err(_) => {}
        Ok(_) => std::future::pending().await,
    }
}

/// What [`read_line`] read.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// A line, in the buffer. The last line counts without a newline too.
    Complete,
    /// A line longer than [`MAX_LINE`], skipped up to and including its newline.
    TooLong,
    /// The client closed its end.
    End,
}

/// Reads the next line into `line`, keeping at most [`MAX_LINE`] bytes of it in memory.
async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> io::Result<Line> {
    line.clear();
    let read = (&mut *reader)
        .take(MAX_LINE + 1)
        .read_until(b'\n', line)
        .await?;
    if read == 0 {
        return Ok(Line::End);
    }
    let within_limit = u64::try_from(read).is_ok_and(|read| read <= MAX_LINE);
    if line.ends_with(b"\n") || within_limit {
        return Ok(Line::Complete);
    }
    loop {
        line.clear();
        let read = (&mut *reader)
            .take(MAX_LINE)
            .read_until(b'\n', line)
            .await?;
        if read == 0 || line.ends_with(b"\n") {
            line.clear();
            return Ok(Line::TooLong);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::spawn_blocking;
    use tempfile::TempDir;
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use super::*;
    use atria_ipc::exchange;

    /// Longer than any exchange takes on a loaded machine.
    const WITHIN: Duration = Duration::from_secs(2);

    /// A server on a temporary runtime directory, with a fake UI side answering its requests.
    struct Running {
        root: TempDir,
        endpoint: Endpoint,
        token: CancellationToken,
        server: JoinHandle<()>,
    }

    impl Running {
        fn start() -> Self {
            Self::start_with(|incoming| {
                let response = fake_ui(&incoming.request);
                incoming.reply.send(response);
            })
        }

        fn start_with(ui: impl Fn(Incoming) + Send + 'static) -> Self {
            let root = TempDir::new().unwrap();
            let endpoint = endpoint(root.path());
            let (requests, mut incoming) = mpsc::channel(4);
            let token = CancellationToken::new();
            let server = Server::bind(&endpoint).unwrap();
            let server = tokio::spawn(server.run(token.clone(), requests));
            tokio::spawn(async move {
                while let Some(request) = incoming.recv().await {
                    ui(request);
                }
            });
            Self {
                root,
                endpoint,
                token,
                server,
            }
        }

        /// Sends `request` with the client `atria msg` uses.
        async fn send(&self, request: Request) -> Result<Response, atria_ipc::Error> {
            let endpoint = self.endpoint.clone();
            timeout(
                WITHIN,
                spawn_blocking(move || exchange(&endpoint, &request, WITHIN, Some(WITHIN))),
            )
            .await
            .unwrap()
            .unwrap()
        }

        async fn connect(&self) -> Client {
            let stream = UnixStream::connect(self.endpoint.socket()).await.unwrap();
            Client(BufReader::new(stream))
        }

        async fn stop(self) -> TempDir {
            self.token.cancel();
            timeout(WITHIN, self.server).await.unwrap().unwrap();
            self.root
        }
    }

    /// A raw client: lines in, lines out.
    struct Client(BufReader<UnixStream>);

    impl Client {
        async fn write(&mut self, bytes: &[u8]) {
            self.0.get_mut().write_all(bytes).await.unwrap();
        }

        async fn response(&mut self) -> Response {
            let mut line = Vec::new();
            timeout(WITHIN, self.0.read_until(b'\n', &mut line))
                .await
                .unwrap()
                .unwrap();
            Response::from_line(&line).unwrap()
        }

        async fn error(&mut self) -> String {
            self.failure().await.1
        }

        async fn failure(&mut self) -> (ErrorCode, String) {
            match self.response().await {
                Response::Error { code, message, .. } => (code, message),
                other => panic!("expected an error, got {other:?}"),
            }
        }
    }

    fn endpoint(root: &Path) -> Endpoint {
        Endpoint::new(Some(root.into()), Some("wayland-test".into())).unwrap()
    }

    fn fake_ui(request: &Request) -> Response {
        match request {
            Request::Call { name, args, .. } if name == "join" => {
                Response::value(Some(args.join(" ")))
            }
            Request::Show { namespace, .. } => {
                Response::error(ErrorCode::NotFound, format!("no window {namespace}"))
            }
            _ => Response::value(None),
        }
    }

    const OK: Response = Response::value(None);

    #[tokio::test]
    async fn requests_reach_the_ui_and_responses_the_client() {
        let running = Running::start();
        assert_eq!(running.send(Request::Reload).await.unwrap(), OK);
        assert_eq!(
            running
                .send(Request::Call {
                    name: "join".into(),
                    args: vec!["a".into(), "b".into()],
                    wait: false,
                })
                .await
                .unwrap(),
            Response::value(Some("a b".into()))
        );
        assert_eq!(
            running
                .send(Request::Show {
                    namespace: "nope".into(),
                    argument: String::new(),
                    output: None,
                })
                .await
                .unwrap(),
            Response::error(ErrorCode::NotFound, "no window nope")
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn a_connection_carries_requests_in_order() {
        let running = Running::start();
        let mut client = running.connect().await;
        client
            .write(b"{\"command\":\"call\",\"name\":\"join\",\"args\":[\"1\"]}\n{\"command\":\"call\",\"name\":\"join\",\"args\":[\"2\"]}\n")
            .await;
        for expected in ["1", "2"] {
            assert_eq!(
                client.response().await,
                Response::value(Some(expected.into()))
            );
        }
        running.stop().await;
    }

    #[tokio::test]
    async fn malformed_lines_get_an_error_and_the_connection_stays() {
        let running = Running::start();
        let mut client = running.connect().await;
        client.write(b"reload\n").await;
        assert!(client.error().await.starts_with("malformed request: "));
        client.write(b"\n").await;
        assert!(client.error().await.starts_with("malformed request: "));
        client.write(b"\xff\xfe\n").await;
        assert!(client.error().await.starts_with("malformed request: "));
        client.write(b"{\"command\":\"reload\"}\n").await;
        assert_eq!(client.response().await, OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn a_line_that_is_not_a_request_gets_the_code_that_says_why() {
        let running = Running::start();
        let mut client = running.connect().await;
        for (line, code) in [
            (&b"reload\n"[..], ErrorCode::Malformed),
            (b"\n", ErrorCode::Malformed),
            (b"{\"command\":\"show\"}\n", ErrorCode::Malformed),
            (b"{\"command\":7}\n", ErrorCode::Malformed),
            (b"{\"command\":\"relaod\"}\n", ErrorCode::UnknownCommand),
            (
                b"{\"command\":\"reboot\",\"x\":1}\n",
                ErrorCode::UnknownCommand,
            ),
        ] {
            client.write(line).await;
            assert_eq!(client.failure().await.0, code, "{line:?}");
        }
        client.write(b"{\"command\":\"relaod\"}\n").await;
        assert_eq!(client.error().await, "unknown command `relaod`");
        running.stop().await;
    }

    #[tokio::test]
    async fn an_overlong_line_gets_an_error_and_the_connection_stays() {
        let running = Running::start();
        let mut client = running.connect().await;
        let long = vec![b'x'; usize::try_from(MAX_LINE * 3).unwrap()];
        client.write(&long).await;
        client.write(b"\n{\"command\":\"reload\"}\n").await;
        assert_eq!(
            client.failure().await,
            (
                ErrorCode::Malformed,
                format!("malformed request: longer than {MAX_LINE} bytes")
            )
        );
        assert_eq!(client.response().await, OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn a_line_of_deep_nesting_gets_malformed_and_the_connection_stays() {
        let running = Running::start();
        let mut client = running.connect().await;
        let mut deep = vec![b'['; usize::try_from(MAX_LINE).unwrap()];
        deep.push(b'\n');
        client.write(&deep).await;
        assert_eq!(client.failure().await.0, ErrorCode::Malformed);
        client.write(b"{\"command\":\"reload\"}\n").await;
        assert_eq!(client.response().await, OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn a_last_line_without_newline_counts() {
        let running = Running::start();
        let mut client = running.connect().await;
        client.write(b"{\"command\":\"quit\"}").await;
        client.0.get_mut().shutdown().await.unwrap();
        assert_eq!(client.response().await, OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn a_request_the_ui_drops_gets_an_error() {
        let running = Running::start_with(drop);
        assert_eq!(
            running.send(Request::Quit).await.unwrap(),
            Response::error(
                ErrorCode::Stopping,
                "the shell dropped the request without answering"
            )
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn a_request_after_the_ui_stopped_gets_an_error() {
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(root.path());
        let (requests, incoming) = mpsc::channel(1);
        drop(incoming);
        let token = CancellationToken::new();
        tokio::spawn(
            Server::bind(&endpoint)
                .unwrap()
                .run(token.clone(), requests),
        );
        let response =
            spawn_blocking(move || exchange(&endpoint, &Request::Reload, WITHIN, Some(WITHIN)))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            response,
            Response::error(ErrorCode::Stopping, "the shell is stopping")
        );
        token.cancel();
    }

    #[tokio::test]
    async fn a_second_instance_is_refused() {
        let running = Running::start();
        match Server::bind(&running.endpoint) {
            Err(Error::AlreadyRunning { pid, .. }) => {
                assert_eq!(pid, Some(std::process::id()));
            }
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
        // the first one still serves
        assert_eq!(running.send(Request::Reload).await.unwrap(), OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn a_stale_socket_is_taken_over() {
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(root.path());
        // what a crashed instance leaves: a socket nobody accepts on, and a lock file nobody holds
        let socket = endpoint.socket();
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        fs::write(socket.with_file_name("ipc.lock"), "4194304999\n").unwrap();
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        assert!(socket.exists());
        assert!(matches!(
            spawn_blocking({
                let endpoint = endpoint.clone();
                move || exchange(&endpoint, &Request::Reload, WITHIN, Some(WITHIN))
            })
            .await
            .unwrap(),
            Err(atria_ipc::Error::NotRunning { .. })
        ));

        let (requests, mut incoming) = mpsc::channel(1);
        let token = CancellationToken::new();
        tokio::spawn(
            Server::bind(&endpoint)
                .unwrap()
                .run(token.clone(), requests),
        );
        tokio::spawn(async move {
            while let Some(request) = incoming.recv().await {
                request.reply.send(OK);
            }
        });
        let response =
            spawn_blocking(move || exchange(&endpoint, &Request::Reload, WITHIN, Some(WITHIN)))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(response, OK);
        token.cancel();
    }

    #[tokio::test]
    async fn stopping_removes_the_socket_and_the_lock() {
        let running = Running::start();
        let endpoint = running.endpoint.clone();
        let mut client = running.connect().await;
        let root = running.stop().await;
        assert!(!endpoint.socket().exists());
        assert!(!endpoint.socket().with_file_name("ipc.lock").exists());
        // the open connection is closed
        let mut rest = Vec::new();
        let read = timeout(WITHIN, client.0.read_to_end(&mut rest))
            .await
            .unwrap();
        assert!(read.is_err() || rest.is_empty());
        // and the display is free again
        let _again = Server::bind(&endpoint).unwrap();
        drop(root);
    }

    #[tokio::test]
    async fn no_instance_is_reported() {
        let root = TempDir::new().unwrap();
        let endpoint = endpoint(root.path());
        let error =
            spawn_blocking(move || exchange(&endpoint, &Request::Reload, WITHIN, Some(WITHIN)))
                .await
                .unwrap()
                .unwrap_err();
        assert!(matches!(error, atria_ipc::Error::NotRunning { .. }));
        assert_eq!(error.to_string(), "no atria runs on wayland-test");
    }

    #[tokio::test]
    async fn a_shell_that_doesnt_answer_times_out() {
        let (held, held_receiver) = mpsc::unbounded_channel();
        let running = Running::start_with(move |incoming| held.send(incoming).unwrap());
        let endpoint = running.endpoint.clone();
        let error = spawn_blocking(move || {
            exchange(
                &endpoint,
                &Request::Reload,
                Duration::from_millis(200),
                None,
            )
        })
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            matches!(error, atria_ipc::Error::TimedOut { after } if after == Duration::from_millis(200)),
            "{error:?}"
        );
        drop(held_receiver);
        running.stop().await;
    }

    /// Defers every request, handing the halves to the test.
    fn deferring() -> (Running, mpsc::UnboundedReceiver<(Request, Pending, Gone)>) {
        let (deferred, receiver) = mpsc::unbounded_channel();
        let running = Running::start_with(move |incoming| {
            let (pending, gone) = incoming.reply.defer();
            let _open = deferred.send((incoming.request, pending, gone));
        });
        (running, receiver)
    }

    const CALL: &str = "{\"command\":\"call\",\"name\":\"pick\"";

    #[tokio::test]
    async fn a_deferred_call_is_answered_later_after_a_pending_line() {
        let (running, mut deferred) = deferring();
        let mut client = running.connect().await;
        client
            .write(format!("{CALL},\"wait\":true}}\n").as_bytes())
            .await;
        assert_eq!(client.response().await, Response::Pending);
        let (_request, pending, _gone) = timeout(WITHIN, deferred.recv()).await.unwrap().unwrap();
        pending.send(Response::value(Some("DP-1".into())));
        assert_eq!(
            client.response().await,
            Response::value(Some("DP-1".into()))
        );
        // the connection serves the next request
        client.write(b"{\"command\":\"reload\"}\n").await;
        let (request, pending, _gone) = timeout(WITHIN, deferred.recv()).await.unwrap().unwrap();
        assert_eq!(request, Request::Reload);
        pending.send(OK);
        assert_eq!(client.response().await, OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn a_client_that_doesnt_wait_hears_no_pending_line() {
        let (running, mut deferred) = deferring();
        let mut client = running.connect().await;
        client.write(format!("{CALL}}}\n").as_bytes()).await;
        let (_request, pending, _gone) = timeout(WITHIN, deferred.recv()).await.unwrap().unwrap();
        pending.send(OK);
        assert_eq!(client.response().await, OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn a_client_that_leaves_ends_the_deferral() {
        let (running, mut deferred) = deferring();
        let mut client = running.connect().await;
        client
            .write(format!("{CALL},\"wait\":true}}\n").as_bytes())
            .await;
        assert_eq!(client.response().await, Response::Pending);
        let (_request, pending, gone) = timeout(WITHIN, deferred.recv()).await.unwrap().unwrap();
        drop(client);
        timeout(WITHIN, gone.wait()).await.unwrap();
        // answering a client that left is harmless
        pending.send(OK);
        running.stop().await;
    }

    #[tokio::test]
    async fn an_answered_deferral_ends_too() {
        let (running, mut deferred) = deferring();
        let mut client = running.connect().await;
        client.write(format!("{CALL}}}\n").as_bytes()).await;
        let (_request, pending, gone) = timeout(WITHIN, deferred.recv()).await.unwrap().unwrap();
        pending.send(OK);
        assert_eq!(client.response().await, OK);
        timeout(WITHIN, gone.wait()).await.unwrap();
        running.stop().await;
    }

    #[tokio::test]
    async fn a_deferral_dropped_unanswered_gets_an_error() {
        let (running, mut deferred) = deferring();
        let mut client = running.connect().await;
        client.write(format!("{CALL}}}\n").as_bytes()).await;
        drop(timeout(WITHIN, deferred.recv()).await.unwrap().unwrap());
        assert_eq!(
            client.error().await,
            "the shell dropped the request without answering"
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn the_client_waits_for_a_deferred_answer_beyond_its_timeout() {
        let (running, mut deferred) = deferring();
        let endpoint = running.endpoint.clone();
        let call = Request::Call {
            name: "pick".into(),
            args: vec![],
            wait: true,
        };
        let client =
            spawn_blocking(move || exchange(&endpoint, &call, Duration::from_millis(100), None));
        let (_request, pending, _gone) = timeout(WITHIN, deferred.recv()).await.unwrap().unwrap();
        sleep(Duration::from_millis(400)).await;
        pending.send(OK);
        assert_eq!(client.await.unwrap().unwrap(), OK);

        // and gives up at its own limit for a handler that never answers
        let endpoint = running.endpoint.clone();
        let call = Request::Call {
            name: "pick".into(),
            args: vec![],
            wait: true,
        };
        let client = spawn_blocking(move || {
            exchange(
                &endpoint,
                &call,
                Duration::from_millis(100),
                Some(Duration::from_millis(200)),
            )
        });
        let held = timeout(WITHIN, deferred.recv()).await.unwrap().unwrap();
        let error = client.await.unwrap().unwrap_err();
        assert!(
            matches!(error, atria_ipc::Error::TimedOut { after } if after == Duration::from_millis(200)),
            "{error:?}"
        );
        drop(held);
        running.stop().await;
    }

    #[tokio::test]
    async fn lines_are_read_up_to_the_limit() {
        let limit = usize::try_from(MAX_LINE).unwrap();
        let mut input = vec![b'a'; limit];
        input.push(b'\n');
        input.extend(vec![b'b'; limit + 1]);
        input.extend(b"\nlast");
        let mut reader = BufReader::new(input.as_slice());
        let mut line = Vec::new();
        assert_eq!(
            read_line(&mut reader, &mut line).await.unwrap(),
            Line::Complete
        );
        assert_eq!(line.len(), limit + 1);
        assert_eq!(
            read_line(&mut reader, &mut line).await.unwrap(),
            Line::TooLong
        );
        assert_eq!(
            read_line(&mut reader, &mut line).await.unwrap(),
            Line::Complete
        );
        assert_eq!(line, b"last");
        assert_eq!(read_line(&mut reader, &mut line).await.unwrap(), Line::End);
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    /// What `read_line` returns for each line of `stream`, with the line's length.
    fn read_all(stream: &[u8], capacity: usize) -> Vec<(Line, usize)> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut reader = BufReader::with_capacity(capacity, stream);
            let mut line = Vec::new();
            let mut lines = Vec::new();
            loop {
                match read_line(&mut reader, &mut line).await.unwrap() {
                    Line::End => return lines,
                    kind => lines.push((kind, line.len())),
                }
            }
        })
    }

    fn lengths() -> impl Strategy<Value = usize> {
        let limit = usize::try_from(MAX_LINE).unwrap();
        prop_oneof![0_usize..20, limit - 3..limit + 4, Just(limit * 4)]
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
        fn a_line_beyond_the_limit_is_skipped_and_the_next_one_read_whole(
            sizes in vec(lengths(), 1..5),
            capacity in prop_oneof![Just(1_usize), Just(7), Just(8 * 1024)],
        ) {
            let limit = usize::try_from(MAX_LINE).unwrap();
            let mut stream = Vec::new();
            for size in &sizes {
                stream.extend(std::iter::repeat_n(b'a', *size));
                stream.push(b'\n');
            }
            let read = read_all(&stream, capacity);
            prop_assert_eq!(read.len(), sizes.len());
            for ((kind, length), size) in read.into_iter().zip(sizes) {
                if size > limit {
                    prop_assert_eq!((kind, length), (Line::TooLong, 0));
                } else {
                    prop_assert_eq!((kind, length), (Line::Complete, size + 1));
                }
            }
        }
    }
}
