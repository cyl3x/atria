//! greetd's IPC protocol, as its `greetd_ipc` crate defines it: JSON messages tagged by `type`,
//! each preceded by its length as a 32-bit integer in the host's byte order. The greeter sends a
//! request and reads exactly one response to it; greetd answers a connection's requests in order.
//!
//! # Notes
//!
//! - **Protocol:** greetd's IPC on the socket in `$GREETD_SOCK`, with the crate's own client on
//!   tokio: JSON tagged by `type`, each message preceded by its length as a u32 in the host's byte
//!   order, as `greetd_ipc` frames it. Requests `create_session`, `post_auth_message_response`,
//!   `start_session` (`cmd`, `env`), `cancel_session`; answers `success`, `error` (`auth_error` or
//!   `error`), and `auth_message` (`visible`, `secret`, `info`, `error`). greetd answers a
//!   connection's requests in order and reads the next only after answering, so one request is in
//!   flight at a time. Reading is cancel-safe: bytes collect in a decoder until a message is whole.
//!   The framing is a length and JSON, fewer lines than wrapping `greetd_ipc`'s types to keep them
//!   private.

use std::io;
use std::path::Path;
use std::task::{Context, Poll, ready};

use atria_core::Secret;
use atria_core::actor::PollNext;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt as _;
use tokio::net::UnixStream;
use zeroize::Zeroizing;

use crate::Error;

/// The longest response read. greetd's carry a PAM message or an error's description, and PAM
/// caps its messages at 512 bytes.
const MAX_RESPONSE: u32 = 64 * 1024;
const PREFIX: usize = size_of::<u32>();

/// A request to greetd. Its `Debug` shows no answer to PAM.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Request {
    /// Begins a login: greetd opens a PAM conversation for the user.
    CreateSession { username: String },
    /// Answers PAM's question; `None` acknowledges an info or error message.
    PostAuthMessageResponse { response: Option<Secret> },
    /// Starts the authenticated session once the greeter has exited. greetd joins `cmd` with
    /// spaces and runs it through `sh -c`, with `env` (`KEY=value`) added to the session's
    /// environment.
    StartSession { cmd: Vec<String>, env: Vec<String> },
    /// Ends the login under way; greetd answers success also when there's none.
    CancelSession,
}

/// greetd's answer to a request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Response {
    /// Done: authenticated after a login's last answer, the session scheduled, or cancelled.
    Success,
    /// Failed.
    Error {
        error_type: ErrorType,
        description: String,
    },
    /// PAM says something; greetd waits for a `PostAuthMessageResponse`.
    AuthMessage {
        auth_message_type: AuthMessageType,
        auth_message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorType {
    /// Authentication refused.
    AuthError,
    /// Anything else.
    Error,
}

/// PAM's message styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuthMessageType {
    /// A question whose answer may show.
    Visible,
    /// A question whose answer is hidden.
    Secret,
    /// Information, answered with nothing.
    Info,
    /// A problem, answered with nothing.
    Error,
}

/// `request` as greetd reads it: its length, then its JSON. The frame is wiped when dropped, and
/// its buffer is reserved for the longest an answer can make it (JSON escapes a byte to at most
/// six), so it never moves while it holds the answer.
///
/// # Errors
///
/// When the JSON is longer than a length prefix can say, which only a 4 GiB answer could make.
pub(crate) fn encode(request: &Request) -> io::Result<Zeroizing<Vec<u8>>> {
    let reserved = match request {
        Request::PostAuthMessageResponse {
            response: Some(answer),
        } => answer.expose().len().saturating_mul(6).saturating_add(128),
        _ => 256,
    };
    let mut frame = Zeroizing::new(Vec::with_capacity(PREFIX.saturating_add(reserved)));
    frame.extend_from_slice(&[0; PREFIX]);
    serde_json::to_writer(&mut *frame, request)?;
    let length = u32::try_from(frame.len().saturating_sub(PREFIX)).map_err(|_too_long| {
        io::Error::new(io::ErrorKind::InvalidInput, "the request is too long")
    })?;
    if let Some(prefix) = frame.get_mut(..PREFIX) {
        prefix.copy_from_slice(&length.to_ne_bytes());
    }
    Ok(frame)
}

/// The connection to greetd: requests go out, responses come in through a decoder that keeps the
/// bytes of a response that hasn't arrived whole.
#[derive(Debug)]
pub(crate) struct Connection {
    stream: UnixStream,
    decoder: Decoder,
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
            decoder: Decoder::default(),
        })
    }

    pub(crate) async fn send(&mut self, request: &Request) -> Result<(), Error> {
        let frame = encode(request).map_err(Error::Send)?;
        self.stream.write_all(&frame).await.map_err(Error::Send)
    }

    /// greetd's next response; `Pending` registers the waker with the socket.
    pub(crate) fn poll_response(&mut self, cx: &mut Context<'_>) -> Poll<Result<Response, Error>> {
        let mut chunk = [0; 1024];
        loop {
            match self.decoder.next() {
                Ok(Some(response)) => return Poll::Ready(Ok(response)),
                Ok(None) => {}
                Err(error) => return Poll::Ready(Err(error)),
            }
            if let Err(error) = ready!(self.stream.poll_read_ready(cx)) {
                return Poll::Ready(Err(Error::Receive(error)));
            }
            match self.stream.try_read(&mut chunk) {
                Ok(0) => return Poll::Ready(Err(Error::Closed)),
                Ok(read) => self.decoder.push(chunk.get(..read).unwrap_or_default()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Poll::Ready(Err(Error::Receive(error))),
            }
        }
    }
}

impl PollNext for Connection {
    type Item = Result<Response, Error>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_response(cx).map(Some)
    }
}

/// Collects the bytes greetd sends and takes complete responses from them.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    buffer: Vec<u8>,
}

impl Decoder {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The next complete response, `None` while its bytes haven't all arrived.
    ///
    /// # Errors
    ///
    /// [`Error::TooLong`] for a length beyond any greetd sends, [`Error::Malformed`] for JSON that
    /// isn't a response.
    pub(crate) fn next(&mut self) -> Result<Option<Response>, Error> {
        let Some(prefix) = self.buffer.first_chunk::<PREFIX>() else {
            return Ok(None);
        };
        let length = u32::from_ne_bytes(*prefix);
        let too_long = Error::TooLong { length };
        if length > MAX_RESPONSE {
            return Err(too_long);
        }
        let end = usize::try_from(length)
            .ok()
            .and_then(|length| length.checked_add(PREFIX))
            .ok_or(too_long)?;
        let Some(body) = self.buffer.get(PREFIX..end) else {
            return Ok(None);
        };
        let response =
            serde_json::from_slice(body).map_err(|source| Error::Malformed(Box::new(source)));
        self.buffer.drain(..end);
        response.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn frame(json: &str) -> Vec<u8> {
        let mut frame = u32::try_from(json.len()).unwrap().to_ne_bytes().to_vec();
        frame.extend_from_slice(json.as_bytes());
        frame
    }

    #[test]
    fn requests_are_greetds_json_after_their_length_in_host_byte_order() {
        for (request, json) in [
            (
                Request::CreateSession {
                    username: "alice".into(),
                },
                r#"{"type":"create_session","username":"alice"}"#,
            ),
            (
                Request::PostAuthMessageResponse {
                    response: Some(Secret::from("hunter2")),
                },
                r#"{"type":"post_auth_message_response","response":"hunter2"}"#,
            ),
            (
                Request::PostAuthMessageResponse { response: None },
                r#"{"type":"post_auth_message_response","response":null}"#,
            ),
            (
                Request::StartSession {
                    cmd: vec!["sway --unsupported-gpu".into()],
                    env: vec!["XDG_SESSION_TYPE=wayland".into()],
                },
                r#"{"type":"start_session","cmd":["sway --unsupported-gpu"],"env":["XDG_SESSION_TYPE=wayland"]}"#,
            ),
            (Request::CancelSession, r#"{"type":"cancel_session"}"#),
        ] {
            assert_eq!(*encode(&request).unwrap(), frame(json), "{json}");
        }
    }

    #[test]
    fn an_answers_frame_is_built_without_moving() {
        for answer in ["a", "\u{1}\u{2}\u{3}", &"é\"\\\n".repeat(500)] {
            let request = Request::PostAuthMessageResponse {
                response: Some(Secret::from(answer)),
            };
            let frame = encode(&request).unwrap();
            let reserved = answer.len() * 6 + 128 + PREFIX;
            assert_eq!(frame.capacity(), reserved, "grew for {answer:?}");
        }
    }

    #[test]
    fn a_requests_debug_output_hides_the_answer() {
        let request = Request::PostAuthMessageResponse {
            response: Some(Secret::from("hunter2")),
        };
        assert!(!format!("{request:?}").contains("hunter2"));
    }

    #[test]
    fn every_response_greetd_sends_reads() {
        let mut decoder = Decoder::default();
        for json in [
            r#"{"type":"success"}"#,
            r#"{"type":"error","error_type":"auth_error","description":"Authentication failure"}"#,
            r#"{"type":"error","error_type":"error","description":"a session is already being configured"}"#,
            r#"{"type":"auth_message","auth_message_type":"secret","auth_message":"Password: "}"#,
            r#"{"type":"auth_message","auth_message_type":"visible","auth_message":"Token: "}"#,
            r#"{"type":"auth_message","auth_message_type":"info","auth_message":"Touch your key"}"#,
            r#"{"type":"auth_message","auth_message_type":"error","auth_message":"Locked"}"#,
        ] {
            decoder.push(&frame(json));
        }
        let mut responses = Vec::new();
        while let Some(response) = decoder.next().unwrap() {
            responses.push(response);
        }
        assert_eq!(
            responses,
            [
                Response::Success,
                Response::Error {
                    error_type: ErrorType::AuthError,
                    description: "Authentication failure".into()
                },
                Response::Error {
                    error_type: ErrorType::Error,
                    description: "a session is already being configured".into()
                },
                Response::AuthMessage {
                    auth_message_type: AuthMessageType::Secret,
                    auth_message: "Password: ".into()
                },
                Response::AuthMessage {
                    auth_message_type: AuthMessageType::Visible,
                    auth_message: "Token: ".into()
                },
                Response::AuthMessage {
                    auth_message_type: AuthMessageType::Info,
                    auth_message: "Touch your key".into()
                },
                Response::AuthMessage {
                    auth_message_type: AuthMessageType::Error,
                    auth_message: "Locked".into()
                },
            ]
        );
    }

    #[test]
    fn a_response_waits_for_all_its_bytes() {
        let bytes = frame(r#"{"type":"success"}"#);
        let mut decoder = Decoder::default();
        for byte in &bytes[..bytes.len() - 1] {
            decoder.push(&[*byte]);
            assert_eq!(decoder.next().unwrap(), None);
        }
        decoder.push(&bytes[bytes.len() - 1..]);
        assert_eq!(decoder.next().unwrap(), Some(Response::Success));
        assert_eq!(decoder.next().unwrap(), None);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let mut decoder = Decoder::default();
        decoder.push(&frame(r#"{"type":"success","since":"0.11"}"#));
        assert_eq!(decoder.next().unwrap(), Some(Response::Success));
    }

    #[test]
    fn a_response_that_isnt_one_is_malformed() {
        for json in [
            "not json",
            r#"{"type":"surprise"}"#,
            r#"{"type":"auth_message","auth_message_type":"telepathy","auth_message":""}"#,
        ] {
            let mut decoder = Decoder::default();
            decoder.push(&frame(json));
            assert_matches!(decoder.next(), Err(Error::Malformed(_)), "{json}");
        }
    }

    #[test]
    fn a_length_beyond_any_response_is_an_error_before_its_bytes_arrive() {
        let mut decoder = Decoder::default();
        decoder.push(&u32::MAX.to_ne_bytes());
        assert_matches!(decoder.next(), Err(Error::TooLong { length: u32::MAX }));
    }

    #[test]
    fn a_response_may_be_as_long_as_the_limit_and_no_longer() {
        let description = "x".repeat(5000);
        let json =
            format!(r#"{{"type":"error","error_type":"error","description":"{description}"}}"#);
        let mut decoder = Decoder::default();
        decoder.push(&u32::try_from(json.len()).unwrap().to_ne_bytes());
        decoder.push(json.as_bytes());
        assert_matches!(decoder.next(), Ok(Some(_)), "a long response");

        let mut decoder = Decoder::default();
        decoder.push(&MAX_RESPONSE.to_ne_bytes());
        assert_matches!(
            decoder.next(),
            Ok(None),
            "the limit itself waits for its bytes"
        );
        let mut decoder = Decoder::default();
        decoder.push(&(MAX_RESPONSE + 1).to_ne_bytes());
        assert_matches!(decoder.next(), Err(Error::TooLong { .. }));
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;
    use serde_json::{Value, json};

    use super::*;

    fn frame(json: &Value) -> Vec<u8> {
        let text = json.to_string();
        let mut frame = u32::try_from(text.len()).unwrap().to_ne_bytes().to_vec();
        frame.extend_from_slice(text.as_bytes());
        frame
    }

    fn responses() -> impl Strategy<Value = (Value, Response)> {
        prop_oneof![
            Just((json!({"type": "success"}), Response::Success)),
            ("\\PC{0,60}", any::<bool>()).prop_map(|(description, auth)| {
                let (name, error_type) = if auth {
                    ("auth_error", ErrorType::AuthError)
                } else {
                    ("error", ErrorType::Error)
                };
                (
                    json!({"type": "error", "error_type": name, "description": description}),
                    Response::Error {
                        error_type,
                        description,
                    },
                )
            }),
            ("\\PC{0,60}", 0_usize..4).prop_map(|(message, style)| {
                let (name, kind) = [
                    ("visible", AuthMessageType::Visible),
                    ("secret", AuthMessageType::Secret),
                    ("info", AuthMessageType::Info),
                    ("error", AuthMessageType::Error),
                ][style];
                (
                    json!({"type": "auth_message", "auth_message_type": name, "auth_message": message}),
                    Response::AuthMessage {
                        auth_message_type: kind,
                        auth_message: message,
                    },
                )
            }),
        ]
    }

    fn drain(decoder: &mut Decoder) -> Result<Vec<Response>, Error> {
        let mut responses = Vec::new();
        while let Some(response) = decoder.next()? {
            responses.push(response);
        }
        Ok(responses)
    }

    proptest! {
        #[test]
        fn decoding_arbitrary_bytes_in_pieces_never_panics(
            pieces in vec(vec(any::<u8>(), 0..64), 0..8),
        ) {
            let mut decoder = Decoder::default();
            for piece in pieces {
                decoder.push(&piece);
                // a refusal is the answer for this input; the decoder is dropped after one
                if drain(&mut decoder).is_err() {
                    break;
                }
            }
        }

        #[test]
        fn responses_decode_the_same_whatever_the_chunks(
            sent in vec(responses(), 0..5),
            cuts in vec(0_usize..30, 0..10),
        ) {
            let stream: Vec<u8> = sent.iter().flat_map(|(json, _)| frame(json)).collect();
            let mut decoder = Decoder::default();
            let mut decoded = Vec::new();
            let mut rest = stream.as_slice();
            for cut in cuts.into_iter().chain(std::iter::once(usize::MAX)) {
                let (piece, after) = rest.split_at(cut.min(rest.len()));
                rest = after;
                decoder.push(piece);
                decoded.extend(drain(&mut decoder).unwrap());
            }
            let expected: Vec<Response> = sent.into_iter().map(|(_, response)| response).collect();
            prop_assert_eq!(decoded, expected);
        }

        #[test]
        fn a_length_beyond_the_limit_is_refused_before_its_bytes_arrive(
            length in MAX_RESPONSE + 1..,
            body in vec(any::<u8>(), 0..32),
        ) {
            let mut decoder = Decoder::default();
            decoder.push(&length.to_ne_bytes());
            decoder.push(&body);
            let refused = matches!(decoder.next(), Err(Error::TooLong { length: _ }));
            prop_assert!(refused);
        }

        #[test]
        fn a_length_within_the_limit_waits_for_its_bytes(
            length in 1..=MAX_RESPONSE,
            body in vec(any::<u8>(), 0..32),
        ) {
            prop_assume!(u32::try_from(body.len()).unwrap() < length);
            let mut decoder = Decoder::default();
            decoder.push(&length.to_ne_bytes());
            decoder.push(&body);
            let waiting = matches!(decoder.next(), Ok(None));
            prop_assert!(waiting);
        }

        #[test]
        fn a_request_is_its_length_and_the_json_of_its_fields(
            user in "\\PC{0,40}",
            answer in "\\PC{0,40}",
            cmd in vec("\\PC{0,20}", 0..4),
            env in vec("\\PC{0,20}", 0..4),
        ) {
            let requests = [
                (Request::CreateSession { username: user.clone() }, json!({"type": "create_session", "username": user})),
                (
                    Request::PostAuthMessageResponse { response: Some(Secret::from(answer.as_str())) },
                    json!({"type": "post_auth_message_response", "response": answer}),
                ),
                (
                    Request::StartSession { cmd: cmd.clone(), env: env.clone() },
                    json!({"type": "start_session", "cmd": cmd, "env": env}),
                ),
            ];
            for (request, json) in requests {
                let encoded = encode(&request).unwrap();
                let (prefix, body) = encoded.split_at(PREFIX);
                prop_assert_eq!(prefix, u32::try_from(body.len()).unwrap().to_ne_bytes());
                prop_assert_eq!(serde_json::from_slice::<Value>(body).unwrap(), json);
            }
        }
    }
}
