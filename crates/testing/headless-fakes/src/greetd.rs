//! A fake greetd on a Unix socket: greetd's IPC protocol (JSON after its length in the host's
//! byte order) with a PAM stack played from a script of [`Step`]s for each user. The session
//! serves one on `greetd.sock` in its runtime directory, where every user logs in with the
//! scenario's password, then its code when it has one, asked after an info message as a second
//! factor would; the greetd service's tests script their own stacks on a socket of theirs. A wrong
//! answer is refused as PAM refuses it, and the login stays until it's cancelled, as greetd's
//! does. A session it's asked to start is logged, never started.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, mpsc};
use tracing::{info, warn};

use crate::Error;
use crate::control::{Fake, Plain, Registry};
use crate::faults::{Record, Tape};

/// The longest request read: a greeter's are a user name, an answer, or a command line.
const MAX_REQUEST: u32 = 64 * 1024;

/// The `[greetd]` section.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    /// Every user's password.
    password: String,
    /// A second factor's code, asked for after the password.
    code: Option<String>,
}

impl Scenario {
    fn script(&self) -> Vec<Step> {
        let mut script = vec![Step::password(&self.password)];
        if let Some(code) = &self.code {
            script.push(Step::info("A code was sent to your phone."));
            script.push(Step::secret("Verification code: ", code));
        }
        script
    }
}

/// One step of a scripted PAM stack.
#[derive(Debug, Clone)]
pub enum Step {
    /// A hidden question and the answer it takes.
    Secret(String, String),
    /// A question whose answer shows, and the answer it takes.
    Visible(String, String),
    Info(String),
    Error(String),
    /// Waits for the test, as a module waits for a security key's touch.
    Hold(Arc<Notify>),
    /// greetd goes away mid-login.
    Hangup,
}

impl Step {
    pub fn secret(prompt: impl Into<String>, answer: impl Into<String>) -> Self {
        Self::Secret(prompt.into(), answer.into())
    }

    pub fn visible(prompt: impl Into<String>, answer: impl Into<String>) -> Self {
        Self::Visible(prompt.into(), answer.into())
    }

    pub fn info(text: impl Into<String>) -> Self {
        Self::Info(text.into())
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::Error(text.into())
    }

    /// The `Password: ` question and the password it takes.
    pub fn password(answer: impl Into<String>) -> Self {
        Self::secret("Password: ", answer)
    }
}

/// The PAM stack each user logs in through.
#[derive(Debug)]
pub struct Accounts {
    users: HashMap<String, Vec<Step>>,
    others: Vec<Step>,
}

impl Accounts {
    /// The listed users with their own scripts; any other user has a password nobody types.
    pub fn users<N: Into<String>>(users: impl IntoIterator<Item = (N, Vec<Step>)>) -> Self {
        Self {
            users: users
                .into_iter()
                .map(|(name, script)| (name.into(), script))
                .collect(),
            others: vec![Step::password("\u{0}nobody types this")],
        }
    }

    /// Every user logs in through `script`.
    pub fn everyone(script: Vec<Step>) -> Self {
        Self {
            users: HashMap::new(),
            others: script,
        }
    }

    fn script(&self, user: &str) -> Vec<Step> {
        self.users.get(user).unwrap_or(&self.others).clone()
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    CreateSession {
        username: String,
    },
    PostAuthMessageResponse {
        response: Option<String>,
    },
    StartSession {
        cmd: Vec<String>,
        #[serde(default)]
        env: Vec<String>,
    },
    CancelSession,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Success,
    Error {
        error_type: &'static str,
        description: String,
    },
    AuthMessage {
        auth_message_type: &'static str,
        auth_message: String,
    },
}

fn error(description: &str) -> Next {
    Next::Respond(Response::Error {
        error_type: "error",
        description: description.to_owned(),
    })
}

enum Next {
    Respond(Response),
    Hangup,
}

/// A login under configuration: the user, and where its script waits.
#[derive(Debug)]
struct Pam {
    user: String,
    steps: Vec<Step>,
    at: usize,
    failed: bool,
}

impl Pam {
    /// The next message, or success at the end of the stack.
    async fn next(&mut self) -> Next {
        loop {
            let Some(step) = self.steps.get(self.at).cloned() else {
                return Next::Respond(Response::Success);
            };
            let (kind, text) = match step {
                Step::Hold(notify) => {
                    notify.notified().await;
                    self.at += 1;
                    continue;
                }
                Step::Hangup => return Next::Hangup,
                Step::Secret(text, _) => ("secret", text),
                Step::Visible(text, _) => ("visible", text),
                Step::Info(text) => ("info", text),
                Step::Error(text) => ("error", text),
            };
            return Next::Respond(Response::AuthMessage {
                auth_message_type: kind,
                auth_message: text,
            });
        }
    }

    async fn answer(&mut self, response: Option<&str>) -> Next {
        let expected = match self.steps.get(self.at) {
            Some(Step::Secret(_, answer) | Step::Visible(_, answer)) => Some(answer.as_str()),
            _ => None,
        };
        if self.failed || response != expected {
            info!(user = self.user, "greetd: a wrong answer, refused");
            self.failed = true;
            return Next::Respond(Response::Error {
                error_type: "auth_error",
                description: "Authentication failure".to_owned(),
            });
        }
        self.at += 1;
        self.next().await
    }

    fn ready(&self) -> bool {
        !self.failed && self.at >= self.steps.len()
    }
}

/// greetd as far as its socket goes: requests answered in order, one login under configuration at
/// a time per connection.
#[derive(Debug)]
pub struct Greetd {
    requests: mpsc::UnboundedReceiver<Value>,
}

/// What the session's control protocol holds of the fake: each request is a call (`create_session`,
/// `post_auth_message_response`, `start_session`, `cancel_session`) with the request as its one
/// argument; a `fail` answers with greetd's error, `auth_error` for the `error` of that name and
/// `error` for any other, and a `delay` holds the answer.
#[derive(Debug, Default, Clone)]
struct Control {
    tape: Arc<Tape>,
}

impl Greetd {
    /// Listens on `socket`, replacing one an earlier run left, and answers each greeter that
    /// connects, on the runtime this is called in. It serves until that runtime ends.
    ///
    /// # Errors
    ///
    /// When the socket can't be bound.
    pub fn listen(socket: &Path, accounts: Accounts) -> Result<Self, Error> {
        Self::serve(socket, accounts, &Control::default())
    }

    fn serve(socket: &Path, accounts: Accounts, control: &Control) -> Result<Self, Error> {
        let listen = |source| Error::Listen {
            path: socket.to_owned(),
            source,
        };
        match std::fs::remove_file(socket) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(listen(error)),
            _ => {}
        }
        let listener = UnixListener::bind(socket).map_err(listen)?;
        let accounts = Arc::new(accounts);
        let control = control.clone();
        let (sender, requests) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        tokio::spawn(serve(
                            stream,
                            Arc::clone(&accounts),
                            sender.clone(),
                            control.clone(),
                        ));
                    }
                    Err(error) => warn!(%error, "greetd: accepting a greeter failed"),
                }
            }
        });
        Ok(Self { requests })
    }

    /// Every request received since the last call, in order.
    pub fn requests(&mut self) -> Vec<Value> {
        let mut requests = Vec::new();
        while let Ok(request) = self.requests.try_recv() {
            requests.push(request);
        }
        requests
    }
}

/// Starts the session's greetd on `socket`.
pub(crate) fn start(socket: &Path, scenario: &Scenario, registry: &Registry) -> Result<(), Error> {
    let control = Control::default();
    Greetd::serve(socket, Accounts::everyone(scenario.script()), &control)?;
    let part = Plain::new("greetd", Arc::clone(&control.tape), || {
        std::future::ready(())
    });
    registry.register(Fake::new("greetd", vec![part]));
    Ok(())
}

async fn serve(
    mut stream: UnixStream,
    accounts: Arc<Accounts>,
    requests: mpsc::UnboundedSender<Value>,
    control: Control,
) {
    info!("greetd: a greeter connected");
    let mut pam: Option<Pam> = None;
    loop {
        let body = match read(&mut stream).await {
            Ok(Some(body)) => body,
            // greetd cancels the login of a greeter that hangs up
            Ok(None) => {
                info!("greetd: the greeter hung up");
                return;
            }
            Err(error) => {
                warn!(%error, "greetd: reading a request failed");
                return;
            }
        };
        let next = match serde_json::from_slice::<Value>(&body) {
            Ok(request) => {
                // nobody listens in the session, where the receiver is dropped
                drop(requests.send(request.clone()));
                let member = request
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                control.tape.record(Record::request(
                    &member,
                    Value::Array(vec![request.clone()]),
                ));
                let hit = control.tape.hit(&member, None);
                if !hit.delay.is_zero() {
                    tokio::time::sleep(hit.delay).await;
                }
                match (hit.fail, serde_json::from_value(request)) {
                    (Some((error, message)), _) => Next::Respond(Response::Error {
                        error_type: if error == "auth_error" {
                            "auth_error"
                        } else {
                            "error"
                        },
                        description: message,
                    }),
                    (None, Ok(request)) => answer(&accounts, &mut pam, request).await,
                    (None, Err(error)) => self::error(&format!("not a request: {error}")),
                }
            }
            Err(error) => self::error(&format!("not a request: {error}")),
        };
        match next {
            Next::Respond(response) => {
                if let Err(error) = write(&mut stream, &response).await {
                    warn!(%error, "greetd: answering failed");
                    return;
                }
            }
            Next::Hangup => {
                info!("greetd: goes away");
                return;
            }
        }
    }
}

async fn answer(accounts: &Accounts, pam: &mut Option<Pam>, request: Request) -> Next {
    match request {
        Request::CreateSession { .. } if pam.is_some() => {
            error("a session is already being configured")
        }
        Request::CreateSession { username } => {
            info!(user = username, "greetd: a login begins");
            let steps = accounts.script(&username);
            pam.insert(Pam {
                user: username,
                steps,
                at: 0,
                failed: false,
            })
            .next()
            .await
        }
        Request::PostAuthMessageResponse { response } => match pam {
            Some(pam) => pam.answer(response.as_deref()).await,
            None => error("no session under configuration"),
        },
        Request::StartSession { cmd, env } => match pam.take() {
            Some(ready) if ready.ready() => {
                info!(
                    user = ready.user,
                    ?cmd,
                    ?env,
                    "greetd: starts this session once the greeter exits (it doesn't, being fake)"
                );
                Next::Respond(Response::Success)
            }
            other => {
                *pam = other;
                error("session is not ready")
            }
        },
        Request::CancelSession => {
            if let Some(cancelled) = pam.take() {
                info!(user = cancelled.user, "greetd: the login was cancelled");
            }
            Next::Respond(Response::Success)
        }
    }
}

/// The next request, `None` when the greeter hung up.
async fn read(stream: &mut UnixStream) -> io::Result<Option<Vec<u8>>> {
    let mut prefix = [0; 4];
    match stream.read_exact(&mut prefix).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = u32::from_ne_bytes(prefix);
    if length > MAX_REQUEST {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a request of {length} bytes"),
        ));
    }
    let mut body = vec![0; usize::try_from(length).unwrap_or(usize::MAX)];
    stream.read_exact(&mut body).await?;
    Ok(Some(body))
}

async fn write(stream: &mut UnixStream, response: &Response) -> io::Result<()> {
    let body = serde_json::to_vec(response)?;
    let length = u32::try_from(body.len())
        .map_err(|_too_long| io::Error::new(io::ErrorKind::InvalidData, "a response too long"))?;
    stream.write_all(&length.to_ne_bytes()).await?;
    stream.write_all(&body).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Registry;

    fn scenario(code: Option<&str>) -> Scenario {
        Scenario {
            password: "hunter2".into(),
            code: code.map(str::to_owned),
        }
    }

    fn request(json: &str) -> Request {
        serde_json::from_str(json).unwrap()
    }

    async fn converse(scenario: &Scenario, requests: &[&str]) -> Vec<String> {
        let accounts = Accounts::everyone(scenario.script());
        let mut pam = None;
        let mut replies = Vec::new();
        for json in requests {
            let Next::Respond(response) = answer(&accounts, &mut pam, request(json)).await else {
                panic!("greetd went away");
            };
            replies.push(serde_json::to_string(&response).unwrap());
        }
        replies
    }

    const CREATE: &str = r#"{"type":"create_session","username":"alice"}"#;
    const START: &str = r#"{"type":"start_session","cmd":["sway"],"env":[]}"#;
    const CANCEL: &str = r#"{"type":"cancel_session"}"#;
    const PASSWORD: &str =
        r#"{"type":"auth_message","auth_message_type":"secret","auth_message":"Password: "}"#;
    const SUCCESS: &str = r#"{"type":"success"}"#;
    const REFUSED: &str =
        r#"{"type":"error","error_type":"auth_error","description":"Authentication failure"}"#;

    fn respond(answer: &str) -> String {
        format!(r#"{{"type":"post_auth_message_response","response":{answer}}}"#)
    }

    #[tokio::test]
    async fn the_password_authenticates_and_the_session_is_accepted() {
        assert_eq!(
            converse(&scenario(None), &[CREATE, &respond(r#""hunter2""#), START]).await,
            [PASSWORD, SUCCESS, SUCCESS]
        );
    }

    #[tokio::test]
    async fn a_code_follows_an_info_message() {
        assert_eq!(
            converse(
                &scenario(Some("123456")),
                &[
                    CREATE,
                    &respond(r#""hunter2""#),
                    &respond("null"),
                    &respond(r#""123456""#),
                    START
                ]
            )
            .await,
            [
                PASSWORD,
                r#"{"type":"auth_message","auth_message_type":"info","auth_message":"A code was sent to your phone."}"#,
                r#"{"type":"auth_message","auth_message_type":"secret","auth_message":"Verification code: "}"#,
                SUCCESS,
                SUCCESS
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_login_stays_until_cancelled() {
        let replies = converse(
            &scenario(None),
            &[
                CREATE,
                &respond(r#""wrong""#),
                START,
                CREATE,
                CANCEL,
                CREATE,
            ],
        )
        .await;
        assert_eq!(replies[1], REFUSED);
        assert!(
            replies[2].contains("session is not ready"),
            "{}",
            replies[2]
        );
        assert!(
            replies[3].contains("already being configured"),
            "{}",
            replies[3]
        );
        assert_eq!(replies[4..], [SUCCESS, PASSWORD]);
    }

    /// Sends one request over the socket and reads greetd's answer.
    async fn exchange(stream: &mut UnixStream, request: &str) -> String {
        let length = u32::try_from(request.len()).unwrap();
        stream.write_all(&length.to_ne_bytes()).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        String::from_utf8(read(stream).await.unwrap().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn the_socket_records_each_request_and_takes_faults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("greetd.sock");
        let registry = Registry::default();
        start(&path, &scenario(None), &registry).unwrap();
        let ask = |request: &'static str| async {
            serde_json::from_str::<Value>(&registry.answer(request).await).unwrap()
        };
        let mut stream = UnixStream::connect(&path).await.unwrap();

        assert_eq!(exchange(&mut stream, CREATE).await, PASSWORD);
        let calls = ask(r#"{"fake":"greetd","op":"calls"}"#).await;
        assert_eq!(calls["ok"][0]["member"], "create_session");
        assert_eq!(calls["ok"][0]["args"][0]["username"], "alice");

        // a fail answers greetd's error, and the login goes on afterwards
        ask(r#"{"fake":"greetd","op":"fail","member":"post_auth_message_response","error":"auth_error","message":"locked out"}"#).await;
        let refused = exchange(&mut stream, &respond(r#""hunter2""#)).await;
        assert_eq!(
            refused,
            r#"{"type":"error","error_type":"auth_error","description":"locked out"}"#
        );
        assert_eq!(
            exchange(&mut stream, &respond(r#""hunter2""#)).await,
            SUCCESS
        );

        // a delay holds the answer
        ask(r#"{"fake":"greetd","op":"delay","member":"start_session","ms":150}"#).await;
        let started = std::time::Instant::now();
        assert_eq!(exchange(&mut stream, START).await, SUCCESS);
        assert!(started.elapsed() >= std::time::Duration::from_millis(150));

        // a reset forgets the log and the faults
        ask(r#"{"fake":"greetd","op":"fail","member":"create_session","error":"error"}"#).await;
        ask(r#"{"fake":"all","op":"reset"}"#).await;
        let calls = ask(r#"{"fake":"greetd","op":"calls"}"#).await;
        assert_eq!(calls["ok"].as_array().map(Vec::len), Some(0));
        assert_eq!(exchange(&mut stream, CREATE).await, PASSWORD);
    }
}
