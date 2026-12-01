//! sway's IPC on tokio: the i3-ipc framing, a connection for requests and events, and waiting for
//! the socket to return. What the messages contain is the reply module's.
//!
//! A message is the magic `i3-ipc`, the payload's length and the message type as u32 in the host's
//! byte order, then the payload, JSON. Events are messages whose type has the high bit set; sway
//! sends them only on a connection that subscribed.

use std::io;
use std::os::unix::fs::FileTypeExt as _;
use std::path::Path;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use atria_core::actor::PollNext;

use crate::Error;
use crate::reply::{
    self, BindingState, CommandOutcome, InputReply, Node, OutputReply, Subscribed, WorkspaceReply,
};

/// Whether a sway listens on `socket`: it is a socket, and a connection to it isn't refused.
/// Blocks on a file system read and a connection, which it gives up waiting for after 200 ms.
#[must_use]
pub fn is_live(socket: &Path) -> bool {
    std::fs::metadata(socket).is_ok_and(|metadata| metadata.file_type().is_socket())
        && accepts_connections(socket)
}

/// The socket the variable's `value` names when sway answers on it: none for an unset or empty
/// variable, or when nothing listens (a user manager that outlives a sway session keeps it).
pub(crate) fn live_socket(value: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    value
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|socket| is_live(socket))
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

const MAGIC: [u8; 6] = *b"i3-ipc";
const HEADER_LEN: usize = 14;
const EVENT_BIT: u32 = 1 << 31;
/// What a read asks for: `Vec`'s own growth would read 64 bytes at a time, one event at a time.
const READ_CHUNK: usize = 16 * 1024;

#[derive(Debug, Clone, Copy)]
enum Request {
    RunCommand = 0,
    GetWorkspaces = 1,
    Subscribe = 2,
    GetOutputs = 3,
    GetTree = 4,
    GetBindingState = 12,
    GetInputs = 100,
}

/// One message as received.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    pub(crate) kind: u32,
    pub(crate) payload: Vec<u8>,
}

impl Frame {
    /// The event type without the event bit, or `None` for a reply.
    pub(crate) fn event(&self) -> Option<u32> {
        (self.kind & EVENT_BIT != 0).then_some(self.kind & !EVENT_BIT)
    }
}

fn encode(kind: u32, payload: &[u8]) -> Result<Vec<u8>, Error> {
    let length = u32::try_from(payload.len()).map_err(|_too_long| {
        Error::Write(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a message longer than 4 GiB",
        ))
    })?;
    let mut message = Vec::with_capacity(HEADER_LEN.saturating_add(payload.len()));
    message.extend_from_slice(&MAGIC);
    message.extend_from_slice(&length.to_ne_bytes());
    message.extend_from_slice(&kind.to_ne_bytes());
    message.extend_from_slice(payload);
    Ok(message)
}

/// Takes the first complete message out of `buffer`, or returns `None` until one is complete.
fn decode(buffer: &mut Vec<u8>) -> Result<Option<Frame>, Error> {
    let Some((header, _)) = buffer.split_first_chunk::<HEADER_LEN>() else {
        return Ok(None);
    };
    let [m0, m1, m2, m3, m4, m5, l0, l1, l2, l3, t0, t1, t2, t3] = *header;
    if [m0, m1, m2, m3, m4, m5] != MAGIC {
        return Err(Error::Magic);
    }
    let length = u32::from_ne_bytes([l0, l1, l2, l3]);
    let kind = u32::from_ne_bytes([t0, t1, t2, t3]);
    // no allocation from the length alone: the buffer grows only with what arrives
    let end = usize::try_from(length)
        .unwrap_or(usize::MAX)
        .saturating_add(HEADER_LEN);
    let Some(payload) = buffer.get(HEADER_LEN..end) else {
        return Ok(None);
    };
    let payload = payload.to_vec();
    buffer.drain(..end);
    Ok(Some(Frame { kind, payload }))
}

/// A connection to sway's socket.
#[derive(Debug)]
pub(crate) struct Connection {
    stream: UnixStream,
    /// Received bytes not yet taken as a message.
    buffer: Vec<u8>,
}

impl Connection {
    pub(crate) async fn connect(path: &Path) -> Result<Self, Error> {
        let stream = UnixStream::connect(path)
            .await
            .map_err(|source| Error::Connect {
                path: path.to_owned(),
                source,
            })?;
        Ok(Self {
            stream,
            buffer: Vec::new(),
        })
    }

    /// A connection over `stream`, for a test that holds the other end.
    #[cfg(test)]
    pub(crate) fn over(stream: UnixStream) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
        }
    }

    pub(crate) async fn tree(&mut self) -> Result<Node, Error> {
        reply::parse("get_tree", &self.request(Request::GetTree, "").await?)
    }

    pub(crate) async fn workspaces(&mut self) -> Result<Vec<WorkspaceReply>, Error> {
        reply::parse(
            "get_workspaces",
            &self.request(Request::GetWorkspaces, "").await?,
        )
    }

    pub(crate) async fn outputs(&mut self) -> Result<Vec<OutputReply>, Error> {
        reply::parse("get_outputs", &self.request(Request::GetOutputs, "").await?)
    }

    pub(crate) async fn inputs(&mut self) -> Result<Vec<InputReply>, Error> {
        reply::parse("get_inputs", &self.request(Request::GetInputs, "").await?)
    }

    /// The name of the binding mode sway is in, `default` outside any.
    pub(crate) async fn binding_mode(&mut self) -> Result<String, Error> {
        let state: BindingState = reply::parse(
            "get_binding_state",
            &self.request(Request::GetBindingState, "").await?,
        )?;
        Ok(state.name)
    }

    pub(crate) async fn run_command(
        &mut self,
        command: &str,
    ) -> Result<Vec<CommandOutcome>, Error> {
        reply::parse(
            "run_command",
            &self.request(Request::RunCommand, command).await?,
        )
    }

    /// Subscribes to `events`, a JSON array of event names. From then on, this connection receives
    /// events through [`poll_frame`](Self::poll_frame) and is no use for other requests.
    pub(crate) async fn subscribe(&mut self, events: &str) -> Result<(), Error> {
        let subscribed: Subscribed = reply::parse(
            "subscribe",
            &self.request(Request::Subscribe, events).await?,
        )?;
        if subscribed.success {
            Ok(())
        } else {
            Err(Error::Subscribe)
        }
    }

    /// Sends a request and returns its reply's payload.
    ///
    /// Not cancel-safe: dropped halfway, it leaves a request without its reply read.
    async fn request(&mut self, request: Request, payload: &str) -> Result<Vec<u8>, Error> {
        let kind = request as u32;
        self.stream
            .write_all(&encode(kind, payload.as_bytes())?)
            .await
            .map_err(Error::Write)?;
        let reply = self.next_frame().await?;
        if reply.kind == kind {
            Ok(reply.payload)
        } else {
            Err(Error::Reply {
                request: kind,
                reply: reply.kind,
            })
        }
    }

    /// Receives the next message.
    ///
    /// Cancel-safe: as a `select!` branch in a loop, losing the race to another branch loses no
    /// message.
    pub(crate) async fn next_frame(&mut self) -> Result<Frame, Error> {
        loop {
            if let Some(frame) = decode(&mut self.buffer)? {
                return Ok(frame);
            }
            self.buffer.reserve(READ_CHUNK);
            if self
                .stream
                .read_buf(&mut self.buffer)
                .await
                .map_err(Error::Read)?
                == 0
            {
                return Err(Error::Closed);
            }
        }
    }

    /// The next message, for a source that polls: `Pending` registers the waker with the socket.
    pub(crate) fn poll_frame(&mut self, cx: &mut Context<'_>) -> Poll<Result<Frame, Error>> {
        loop {
            match decode(&mut self.buffer) {
                Ok(Some(frame)) => return Poll::Ready(Ok(frame)),
                Ok(None) => {}
                Err(error) => return Poll::Ready(Err(error)),
            }
            if let Err(error) = ready!(self.stream.poll_read_ready(cx)) {
                return Poll::Ready(Err(Error::Read(error)));
            }
            self.buffer.reserve(READ_CHUNK);
            match self.stream.try_read_buf(&mut self.buffer) {
                Ok(0) => return Poll::Ready(Err(Error::Closed)),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Poll::Ready(Err(Error::Read(error))),
            }
        }
    }

    /// The next message among those that have already arrived, without waiting for more.
    pub(crate) fn buffered_frame(&mut self) -> Result<Option<Frame>, Error> {
        loop {
            if let Some(frame) = decode(&mut self.buffer)? {
                return Ok(Some(frame));
            }
            self.buffer.reserve(READ_CHUNK);
            match self.stream.try_read_buf(&mut self.buffer) {
                Ok(0) => return Ok(None),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(Error::Read(error)),
            }
        }
    }
}

impl PollNext for Connection {
    type Item = Result<Frame, Error>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_frame(cx).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::time::Duration;

    use atria_core::{Recover, Recovery};
    use tempfile::TempDir;
    use tokio::time::timeout;

    use super::*;

    #[test]
    fn a_socket_is_live_only_while_something_listens() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("sway.sock");
        assert!(!is_live(&path), "no file");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(is_live(&path));
        drop(listener);
        assert!(
            path.exists() && !is_live(&path),
            "a socket nobody listens on"
        );
        // what `$SWAYSOCK` names becomes the config's socket only while sway listens
        let named = |path: &Path| live_socket(Some(path.as_os_str().to_owned()));
        assert_eq!(named(&path), None, "a socket nobody listens on");
        let listener =
            std::os::unix::net::UnixListener::bind(directory.path().join("live.sock")).unwrap();
        assert!(named(&directory.path().join("live.sock")).is_some());
        assert_eq!(live_socket(Some("".into())), None);
        assert_eq!(live_socket(None), None);
        drop(listener);
        std::fs::write(directory.path().join("plain"), "").unwrap();
        assert!(!is_live(&directory.path().join("plain")), "not a socket");
    }

    const A_WHILE: Duration = Duration::from_secs(5);

    fn frame(kind: u32, payload: &[u8]) -> Frame {
        Frame {
            kind,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn a_message_is_magic_length_type_and_payload() {
        let message = encode(4, b"{}").unwrap();
        let mut expected = b"i3-ipc".to_vec();
        expected.extend_from_slice(&2_u32.to_ne_bytes());
        expected.extend_from_slice(&4_u32.to_ne_bytes());
        expected.extend_from_slice(b"{}");
        assert_eq!(message, expected);
    }

    #[test]
    fn a_message_split_anywhere_decodes_once_complete() {
        let message = encode(EVENT_BIT | 3, br#"{"change":"focus"}"#).unwrap();
        for split in 0..message.len() {
            let (first, second) = message.split_at(split);
            let mut buffer = first.to_vec();
            assert_eq!(decode(&mut buffer).unwrap(), None, "split at {split}");
            buffer.extend_from_slice(second);
            assert_eq!(
                decode(&mut buffer).unwrap(),
                Some(frame(EVENT_BIT | 3, br#"{"change":"focus"}"#))
            );
            assert_eq!(buffer, b"");
        }
    }

    #[test]
    fn messages_received_together_decode_in_order() {
        let mut buffer = encode(1, b"[]").unwrap();
        buffer.extend(encode(EVENT_BIT | 5, b"{}").unwrap());
        buffer.extend(encode(0, b"").unwrap());
        buffer.extend_from_slice(b"i3-");

        assert_eq!(decode(&mut buffer).unwrap(), Some(frame(1, b"[]")));
        assert_eq!(
            decode(&mut buffer).unwrap(),
            Some(frame(EVENT_BIT | 5, b"{}"))
        );
        assert_eq!(decode(&mut buffer).unwrap(), Some(frame(0, b"")));
        assert_eq!(decode(&mut buffer).unwrap(), None);
        assert_eq!(buffer, b"i3-");
    }

    #[test]
    fn a_message_without_the_magic_is_an_error() {
        let mut buffer = encode(4, b"{}").unwrap();
        buffer[0] = b'x';
        assert_matches!(decode(&mut buffer), Err(Error::Magic));
    }

    #[test]
    fn a_huge_length_waits_for_its_payload_without_allocating() {
        let mut buffer = b"i3-ipc".to_vec();
        buffer.extend_from_slice(&u32::MAX.to_ne_bytes());
        buffer.extend_from_slice(&4_u32.to_ne_bytes());
        assert_eq!(decode(&mut buffer).unwrap(), None);
        assert_eq!(buffer.len(), HEADER_LEN);
    }

    #[test]
    fn events_have_the_high_bit_set() {
        assert_eq!(frame(EVENT_BIT | 5, b"").event(), Some(5));
        assert_eq!(frame(EVENT_BIT, b"").event(), Some(0));
        assert_eq!(frame(4, b"").event(), None);
    }

    /// A listener whose backlog is full, as sway's is while it's busy: it listens with a short
    /// one and accepts from its event loop.
    fn full_backlog(
        path: &Path,
    ) -> (
        std::os::unix::net::UnixListener,
        std::os::unix::net::UnixStream,
    ) {
        let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
        rustix::net::listen(&listener, 0).unwrap();
        let queued = std::os::unix::net::UnixStream::connect(path).unwrap();
        (listener, queued)
    }

    #[tokio::test]
    async fn a_missing_socket_is_a_connect_error_until_the_backend_returns() {
        let dir = TempDir::new().unwrap();
        let error = Connection::connect(&dir.path().join("sway.sock"))
            .await
            .unwrap_err();
        assert_matches!(&error, Error::Connect { source, .. } if source.kind() == io::ErrorKind::NotFound);
        assert_eq!(error.recovery(), Recovery::Unavailable);
    }

    #[tokio::test]
    async fn a_socket_left_behind_is_a_connect_error_to_retry() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sway.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let error = Connection::connect(&path).await.unwrap_err();
        assert_matches!(&error, Error::Connect { source, .. } if source.kind() == io::ErrorKind::ConnectionRefused);
        assert_eq!(error.recovery(), Recovery::Retry);
    }

    #[tokio::test]
    async fn a_full_backlog_is_a_connect_error_to_retry() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sway.sock");
        let _busy = full_backlog(&path);
        let error = Connection::connect(&path).await.unwrap_err();
        assert_matches!(&error, Error::Connect { source, .. } if source.kind() == io::ErrorKind::WouldBlock);
        assert_eq!(error.recovery(), Recovery::Retry);
    }

    #[tokio::test]
    async fn waiting_ends_at_once_when_the_backlog_is_full() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sway.sock");
        let _busy = full_backlog(&path);
        timeout(A_WHILE, atria_core::wait_for_socket(&path))
            .await
            .unwrap()
            .unwrap();
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    fn messages() -> impl Strategy<Value = Vec<(u32, Vec<u8>)>> {
        vec((any::<u32>(), vec(any::<u8>(), 0..64)), 0..6)
    }

    /// Feeds `stream` in pieces of the given sizes, taking every message that is complete after
    /// each piece, as `next_frame` does.
    fn decode_in_pieces(stream: &[u8], cuts: &[usize]) -> Result<Vec<Frame>, Error> {
        let mut buffer = Vec::new();
        let mut frames = Vec::new();
        let mut rest = stream;
        for cut in cuts.iter().copied().chain(std::iter::once(usize::MAX)) {
            let (piece, after) = rest.split_at(cut.min(rest.len()));
            rest = after;
            buffer.extend_from_slice(piece);
            while let Some(frame) = decode(&mut buffer)? {
                frames.push(frame);
            }
        }
        Ok(frames)
    }

    proptest! {
        #[test]
        fn decoding_arbitrary_bytes_never_panics(bytes in vec(any::<u8>(), 0..256)) {
            let mut buffer = bytes;
            drop(decode(&mut buffer));
        }

        #[test]
        fn decoding_a_header_of_any_length_and_type_never_panics(
            length: u32,
            kind: u32,
            payload in vec(any::<u8>(), 0..64),
        ) {
            let mut buffer = b"i3-ipc".to_vec();
            buffer.extend_from_slice(&length.to_ne_bytes());
            buffer.extend_from_slice(&kind.to_ne_bytes());
            buffer.extend_from_slice(&payload);
            drop(decode(&mut buffer));
        }

        #[test]
        fn a_message_decodes_to_what_was_encoded(kind: u32, payload in vec(any::<u8>(), 0..256)) {
            let mut buffer = encode(kind, &payload).unwrap();
            prop_assert_eq!(decode(&mut buffer).unwrap(), Some(Frame { kind, payload }));
            prop_assert!(buffer.is_empty());
        }

        #[test]
        fn messages_decode_the_same_whatever_the_chunks(
            sent in messages(),
            cuts in vec(0_usize..40, 0..12),
        ) {
            let stream: Vec<u8> = sent
                .iter()
                .flat_map(|(kind, payload)| encode(*kind, payload).unwrap())
                .collect();
            let expected: Vec<Frame> = sent
                .into_iter()
                .map(|(kind, payload)| Frame { kind, payload })
                .collect();
            prop_assert_eq!(decode_in_pieces(&stream, &cuts).unwrap(), expected);
        }

        #[test]
        fn a_length_beyond_what_arrived_waits_without_taking_or_growing_the_buffer(
            length in 1_u32..,
            kind: u32,
            payload in vec(any::<u8>(), 0..64),
        ) {
            let arrived = u32::try_from(payload.len()).unwrap();
            prop_assume!(length > arrived);
            let mut buffer = b"i3-ipc".to_vec();
            buffer.extend_from_slice(&length.to_ne_bytes());
            buffer.extend_from_slice(&kind.to_ne_bytes());
            buffer.extend_from_slice(&payload);
            let before = buffer.clone();
            prop_assert_eq!(decode(&mut buffer).unwrap(), None);
            prop_assert_eq!(buffer, before);
        }

        #[test]
        fn events_of_any_type_and_payload_never_panic(
            kind in prop_oneof![0_u32..30, any::<u32>()],
            payload in prop_oneof![vec(any::<u8>(), 0..3), vec(any::<u8>(), 0..256)],
        ) {
            drop(reply::event(kind, &payload));
        }

        #[test]
        fn event_payloads_that_are_json_never_panic(kind in 0_u32..30, text in "\\PC{0,80}") {
            drop(reply::event(kind, text.as_bytes()));
            drop(reply::event(kind, format!("{{\"change\":\"title\",\"container\":{{\"id\":1,\"name\":\"{text}\"}}}}").as_bytes()));
        }

        #[test]
        fn the_tree_and_the_lists_never_panic_on_arbitrary_text(payload in vec(any::<u8>(), 0..256)) {
            drop(reply::parse::<Node>("get_tree", &payload));
            drop(reply::parse::<Vec<WorkspaceReply>>("get_workspaces", &payload));
            drop(reply::parse::<Vec<OutputReply>>("get_outputs", &payload));
            drop(reply::parse::<Vec<InputReply>>("get_inputs", &payload));
        }

        #[test]
        fn a_binding_that_asks_for_nothing_is_no_request(blank in " {0,3}") {
            let command = format!("nop atria {blank}");
            prop_assert_eq!(reply::shell_binding(&command), None);
        }

        #[test]
        fn a_shell_binding_is_never_empty(command in "( *nop +atria +)?\\PC{0,40}") {
            if let Some(rest) = reply::shell_binding(&command) {
                prop_assert!(!rest.is_empty());
            }
        }
    }
}
