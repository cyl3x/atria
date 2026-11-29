//! The [`Greetd`] service, an actor: a run connects to greetd, reads the users, sessions and
//! remembered choice, and then turns the global's actions into greetd's requests and its answers
//! into the published [`Stage`].
//!
//! **What holds the actor up:** a request is a few bytes written to greetd's local socket, which
//! greetd reads at once; the remembered file is written on the blocking pool and awaited before
//! `started` is published, since the greeter exits right after.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::task::Context;

use atria_core::actor::{Attempt, Ctx, DemandOf, Done, Failure, Work};
use atria_core::definition::service;
use atria_core::spawn_blocking;
use atria_core::ui::Ui;
use tracing::{debug, info, warn};

use crate::Error;
use crate::conversation::Conversation;
use crate::files;
use crate::ipc::{Connection, Request, Response};
use crate::state::{GreetdState, Remembered, Session, SessionId, Stage, User, UserName};
use crate::view::{Answer, Cancel, GreetdFailureReason, GreetdView, Login, Start, failure_of};
use crate::{sessions, users};

/// The XDG base directory specification's data directories, where `XDG_DATA_DIRS` is unset.
const DATA_DIRS: &str = "/usr/local/share:/usr/share";
const SESSIONS: &str = "wayland-sessions";

/// Where the service finds its backends and keeps its files. Each is explicit, so that a test
/// can't reach the real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// greetd's socket, `None` when the shell wasn't started by greetd.
    pub greetd: Option<PathBuf>,
    /// Directories of sessions' desktop files, the first one winning for an id.
    pub sessions: Vec<PathBuf>,
    /// The user database, `/etc/passwd`.
    pub passwd: PathBuf,
    /// `AccountsService`'s icons directory, where a file named like a user is their picture.
    pub avatars: PathBuf,
    /// The file remembering the last login's user and session, `None` to remember nothing. The
    /// greeter's user must be able to write its directory.
    pub memory: Option<PathBuf>,
}

impl Backends {
    /// The machine's own, from the environment greetd and the greeter's wrapper set:
    ///
    /// - `greetd`: `$GREETD_SOCK`;
    /// - `sessions`: `wayland-sessions` in each of `$XDG_DATA_DIRS` (by default `/usr/local/share`
    ///   and `/usr/share`), then in `/usr/share` if it isn't among them;
    /// - `passwd`: `/etc/passwd`, or the file `$ATRIA_TEST_GREETD_PASSWD` names (a test's);
    /// - `avatars`: `/var/lib/AccountsService/icons`;
    /// - `memory`: `atria/greetd.json` in `$XDG_STATE_HOME`, or in `$HOME/.local/state`.
    ///
    /// Relative directories in these variables don't count, as the XDG base directory
    /// specification says.
    #[must_use]
    pub fn system() -> Self {
        Self::from_env(|name| std::env::var_os(name))
    }

    fn from_env(env: impl Fn(&str) -> Option<OsString>) -> Self {
        let absolute = |name: &str| {
            env(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let data_dirs = env("XDG_DATA_DIRS")
            .filter(|dirs| !dirs.is_empty())
            .unwrap_or_else(|| DATA_DIRS.into());
        let mut sessions: Vec<PathBuf> = std::env::split_paths(&data_dirs)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(SESSIONS))
            .collect();
        let usr = PathBuf::from("/usr/share").join(SESSIONS);
        if !sessions.contains(&usr) {
            sessions.push(usr);
        }
        let state = absolute("XDG_STATE_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".local/state")));
        Self {
            greetd: env("GREETD_SOCK")
                .filter(|socket| !socket.is_empty())
                .map(PathBuf::from),
            sessions,
            passwd: absolute("ATRIA_TEST_GREETD_PASSWD")
                .unwrap_or_else(|| PathBuf::from("/etc/passwd")),
            avatars: PathBuf::from("/var/lib/AccountsService/icons"),
            memory: state.map(|state| state.join("atria").join("greetd.json")),
        }
    }
}

/// What the service keeps across its runs: its backends, and what ends the shell once greetd
/// accepted a session.
#[derive(Clone)]
pub struct GreetdConfig {
    backends: Backends,
    quit: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for GreetdConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GreetdConfig")
            .field("backends", &self.backends)
            .finish_non_exhaustive()
    }
}

impl GreetdConfig {
    /// The machine's own backends ([`Backends::system`]); once greetd accepted a session, the
    /// runtime quits through `ui`, as `atria msg quit` does, so greetd can start it.
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        Self::new(Backends::system(), move || {
            ui.tell(|platform| platform.quit());
        })
    }

    /// For `backends`, calling `quit` once greetd accepted a session: for a test, which never
    /// quits anything.
    #[must_use]
    pub fn new(backends: Backends, quit: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            backends,
            quit: Arc::new(quit),
        }
    }
}

/// What a run reads before it publishes.
struct Choices {
    users: Vec<User>,
    sessions: Vec<Session>,
    remembered: Remembered,
}

impl Choices {
    /// Reads the users, sessions, and remembered choice on the blocking pool.
    async fn read(backends: &Backends) -> Self {
        let backends = backends.clone();
        let reading = spawn_blocking(move || {
            let users = users::read(&backends.passwd, &backends.avatars);
            let sessions = sessions::read(&backends.sessions);
            let remembered = backends
                .memory
                .as_deref()
                .map(files::load)
                .unwrap_or_default();
            let remembered = Remembered {
                user: remembered
                    .user
                    .filter(|name| users.iter().any(|user| user.name == *name)),
                sessions: remembered
                    .sessions
                    .into_iter()
                    .filter(|entry| {
                        users.iter().any(|user| user.name == entry.user)
                            && sessions.iter().any(|session| session.id == entry.session)
                    })
                    .collect(),
            };
            Self {
                users,
                sessions,
                remembered,
            }
        });
        reading.await.unwrap_or_else(|join_error| {
            warn!(%join_error, "reading the users and sessions failed, offering none");
            Self {
                users: Vec::new(),
                sessions: Vec::new(),
                remembered: Remembered::default(),
            }
        })
    }
}

/// The greetd service. A run connects to greetd's socket, reads the users, sessions, and
/// remembered choice, publishes them, then follows the actions and greetd's answers. Once greetd
/// accepts a session, the run remembers the user and session, and only then publishes
/// [`Stage::Started`] and asks the runtime to quit: the greeter may exit as soon as it sees it.
/// A login under way when a run ends is lost: greetd cancels it when the connection closes.
/// Fails with:
///
/// - [`Error::NotUnderGreetd`], and [`Error::Connect`] when the socket doesn't exist:
///   [`Recovery::Unavailable`](atria_core::Recovery), for good, since greetd creates its socket
///   before it starts the greeter;
/// - every other error, such as a connection greetd closes or an answer that doesn't read:
///   [`Recovery::Retry`](atria_core::Recovery).
///
/// A failed login is the state's [`Stage::Failed`], not an error; neither is a file that can't be
/// written, which is logged.
pub struct Greetd {
    connection: Connection,
    conversation: Conversation,
    memory: Option<PathBuf>,
    quit: Arc<dyn Fn() + Send + Sync>,
    /// What the latest accepted start asked for: a launch belongs to it.
    remember: bool,
    /// The conversation's attempt, the login's: it ends as the login moves on, and an answer or a
    /// start reports through it.
    attempt: Option<Attempt<GreetdFailureReason>>,
}

impl std::fmt::Debug for Greetd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Greetd")
            .field("conversation", &self.conversation)
            .finish_non_exhaustive()
    }
}

#[service(state = GreetdState, view = GreetdView, failure = GreetdFailureReason)]
impl Greetd {
    async fn start(config: &GreetdConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let socket = config
            .backends
            .greetd
            .as_deref()
            .ok_or(Error::NotUnderGreetd)?;
        let connection = Connection::connect(socket).await?;
        let Choices {
            users,
            sessions,
            remembered,
        } = Choices::read(&config.backends).await;
        ctx.publish(GreetdState {
            login: Stage::Idle,
            notices: Vec::new(),
            users,
            sessions,
            remembered,
        });
        Ok(Self {
            connection,
            conversation: Conversation::default(),
            memory: config.backends.memory.clone(),
            quit: Arc::clone(&config.quit),
            remember: true,
            attempt: None,
        })
    }

    /// greetd's answer, while a request waits for one: nothing follows the socket at rest.
    fn work_for(&self, _demand: &DemandOf<Self>) -> Work<Self> {
        let mut work = Work::new();
        if self.conversation.waiting() {
            work.source(
                "greetd",
                |greetd: &mut Self, cx: &mut Context<'_>| greetd.connection.poll_response(cx),
                Self::answered,
            );
        }
        work
    }

    /// The socket is never expected to appear: greetd creates it before it starts the greeter.
    async fn wait_for_backend(_config: &GreetdConfig, _cause: &Error) -> Result<(), Error> {
        std::future::pending().await
    }

    #[action]
    async fn log_in(
        &mut self,
        Login { user_id, password }: Login,
        ctx: &mut Ctx<Self>,
    ) -> Done<GreetdFailureReason, Error> {
        if user_id.is_empty() {
            return Err(Failure::new(GreetdFailureReason::Invalid, "no user to log in").into());
        }
        if started(self.conversation.login()) {
            return Err(refused_starting());
        }
        let secret = (!password.is_empty()).then_some(password);
        let request = self.conversation.begin(UserName(user_id), secret);
        self.attempt = Some(ctx.attempt());
        self.proceed(request, None, ctx).await?;
        Ok(())
    }

    #[action]
    async fn answer_prompt(
        &mut self,
        Answer { text }: Answer,
        ctx: &mut Ctx<Self>,
    ) -> Done<GreetdFailureReason, Error> {
        self.attempt = Some(ctx.attempt());
        if !matches!(self.conversation.login(), Stage::Prompt { .. }) {
            debug!("no question to answer, dropped an answer");
            // the call began the attempt again: it ends as the login stands
            self.end_attempt();
            return Ok(());
        }
        let request = self.conversation.answer(text);
        self.proceed(request, None, ctx).await?;
        Ok(())
    }

    #[action]
    async fn start_session(
        &mut self,
        Start {
            session_id,
            remember,
        }: Start,
        ctx: &mut Ctx<Self>,
    ) -> Done<GreetdFailureReason, Error> {
        self.attempt = Some(ctx.attempt());
        let session = SessionId(session_id);
        let Some(found) = ctx
            .published()
            .sessions
            .iter()
            .find(|candidate| candidate.id == session)
            .cloned()
        else {
            warn!(%session, "no such session, dropped a start");
            self.end_attempt();
            return Ok(());
        };
        if matches!(
            self.conversation.login(),
            Stage::Idle | Stage::Failed { .. } | Stage::Started { .. }
        ) {
            debug!("no login to start a session for, dropped a start");
            self.end_attempt();
            return Ok(());
        }
        self.remember = remember;
        let request = self.conversation.start(found);
        self.proceed(request, None, ctx).await?;
        Ok(())
    }

    #[action]
    async fn cancel_login(&mut self, _: Cancel, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let request = self.conversation.cancel();
        self.proceed(request, None, ctx).await
    }
}

impl Greetd {
    /// greetd's answer to the request in flight.
    async fn answered(
        &mut self,
        response: Result<Response, Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let response = response?;
        debug!(?response, "greetd answered");
        let request = self.conversation.receive(response);
        let remembered = self.launched(ctx).await;
        self.proceed(request, remembered, ctx).await
    }

    /// The choice to publish with a session greetd just accepted, saved before the state says it
    /// started; `None` for any other answer, or a login that asks not to be remembered.
    async fn launched(&self, ctx: &Ctx<Self>) -> Option<Remembered> {
        let Stage::Started { user, session } = self.conversation.login() else {
            return None;
        };
        if !self.remember || started(&ctx.published().login) {
            return None;
        }
        let mut remembered = ctx.published().remembered.clone();
        remembered.remember(user.clone(), session.clone());
        if let Some(path) = &self.memory {
            files::save(path, remembered.clone()).await;
        }
        Some(remembered)
    }

    /// Sends the request the conversation ended up with and publishes where it stands, with the
    /// choice a launch remembered.
    async fn proceed(
        &mut self,
        request: Option<Request>,
        remembered: Option<Remembered>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        if let Some(request) = request {
            debug!(?request, "asking greetd");
            self.connection.send(&request).await?;
        }
        let login = self.conversation.login();
        let launched = started(login) && !started(&ctx.published().login);
        ctx.update(|state| {
            state.login = login.clone();
            state.notices = self.conversation.notices().to_vec();
            if let Some(remembered) = remembered {
                state.remembered = remembered;
            }
        });
        if launched {
            info!("greetd starts the session once the greeter exits: quitting");
            (self.quit)();
        }
        self.end_attempt();
        Ok(())
    }

    /// Ends the attempt once the login has moved past what greetd works on: a question, the user's
    /// acceptance or the session ends it `done`, a failed login fails it, a cancelled one ends it
    /// `cancelled`. While greetd works it stays open.
    fn end_attempt(&mut self) {
        let ended = match self.conversation.login() {
            Stage::Busy { .. } => return,
            Stage::Prompt { .. } | Stage::Authenticated { .. } | Stage::Started { .. } => None,
            Stage::Failed { failure, .. } => Some(failure_of(failure)),
            Stage::Idle => Some(Failure::new(
                GreetdFailureReason::Cancelled,
                "the login was cancelled",
            )),
        };
        if let Some(pending) = self.attempt.take() {
            match ended {
                None => pending.done(),
                Some(failure) => pending.fail(failure),
            }
        }
    }
}

/// What a call that a starting session refuses says.
fn refused_starting() -> atria_core::actor::Fail<GreetdFailureReason, Error> {
    Failure::new(GreetdFailureReason::NotAllowed, "a session is starting").into()
}

fn started(login: &Stage) -> bool {
    matches!(login, Stage::Started { .. })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::HashMap;
    use std::future::poll_fn;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use atria_core::Secret;
    use atria_core::actor::{Actor as _, Demand};
    use atria_headless_fakes::greetd::{Accounts, Greetd as FakeGreetd, Step};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::state::PromptKind;

    fn backends(vars: &[(&str, &str)]) -> Backends {
        let vars: HashMap<&str, OsString> = vars
            .iter()
            .map(|&(name, value)| (name, OsString::from(value)))
            .collect();
        Backends::from_env(|name| vars.get(name).cloned())
    }

    #[test]
    fn the_environment_names_the_backends_and_files() {
        let backends = backends(&[
            ("GREETD_SOCK", "/run/greetd-42.sock"),
            (
                "XDG_DATA_DIRS",
                "/run/current-system/sw/share:relative:/usr/share",
            ),
            ("XDG_STATE_HOME", "/var/lib/greeter"),
            ("ATRIA_TEST_GREETD_PASSWD", "/tmp/test/passwd"),
        ]);
        assert_eq!(
            backends,
            Backends {
                greetd: Some("/run/greetd-42.sock".into()),
                sessions: vec![
                    "/run/current-system/sw/share/wayland-sessions".into(),
                    "/usr/share/wayland-sessions".into(),
                ],
                passwd: "/tmp/test/passwd".into(),
                avatars: "/var/lib/AccountsService/icons".into(),
                memory: Some("/var/lib/greeter/atria/greetd.json".into()),
            }
        );
    }

    #[test]
    fn without_the_environment_the_defaults_apply_and_files_are_none() {
        let backends = backends(&[("XDG_STATE_HOME", "relative")]);
        assert_eq!(backends.greetd, None);
        assert_eq!(
            backends.sessions,
            [
                PathBuf::from("/usr/local/share/wayland-sessions"),
                PathBuf::from("/usr/share/wayland-sessions")
            ]
        );
        assert_eq!(backends.memory, None);
    }

    #[test]
    fn the_state_home_falls_back_to_home() {
        let backends = backends(&[("HOME", "/home/greeter")]);
        assert_eq!(
            backends.memory,
            Some("/home/greeter/.local/state/atria/greetd.json".into())
        );
    }

    /// The fake greetd with alice's password `hunter2`, and a config whose backends have no files.
    fn fake(dir: &TempDir) -> (FakeGreetd, GreetdConfig, Arc<AtomicUsize>) {
        let socket = dir.path().join("greetd.sock");
        let greetd = FakeGreetd::listen(
            &socket,
            Accounts::users([("alice", vec![Step::password("hunter2")])]),
        )
        .unwrap();
        let quits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&quits);
        let config = GreetdConfig::new(
            Backends {
                greetd: Some(socket),
                sessions: Vec::new(),
                passwd: dir.path().join("passwd"),
                avatars: dir.path().join("icons"),
                memory: None,
            },
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
            },
        );
        (greetd, config, quits)
    }

    #[tokio::test]
    async fn work_for_follows_the_socket_only_while_greetd_owes_an_answer() {
        let dir = TempDir::new().unwrap();
        let (_greetd, config, _quits) = fake(&dir);
        let mut ctx = Ctx::detached();
        let mut greetd = Greetd::start(&config, &mut ctx).await.unwrap();
        assert_eq!(
            greetd.work_for(&Demand::default()).described(),
            Vec::<String>::new()
        );

        greetd
            .log_in(
                Login {
                    user_id: "alice".into(),
                    password: Secret::from(""),
                },
                &mut ctx,
            )
            .await
            .unwrap();
        assert_eq!(greetd.work_for(&Demand::default()).described(), ["greetd"]);

        let response = poll_fn(|cx| greetd.connection.poll_response(cx)).await;
        greetd.answered(response, &mut ctx).await.unwrap();
        assert_eq!(
            greetd.work_for(&Demand::default()).described(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_its_request_reaches_greetd() {
        let dir = TempDir::new().unwrap();
        let (mut fake, config, quits) = fake(&dir);
        let mut ctx = Ctx::detached();
        let mut greetd = Greetd::start(&config, &mut ctx).await.unwrap();
        assert_eq!(ctx.published().login, Stage::Idle);

        greetd
            .log_in(
                Login {
                    user_id: "alice".into(),
                    password: Secret::from(""),
                },
                &mut ctx,
            )
            .await
            .unwrap();
        assert_eq!(
            ctx.published().login,
            Stage::Busy {
                user: UserName("alice".into())
            }
        );
        let response = poll_fn(|cx| greetd.connection.poll_response(cx)).await;
        greetd.answered(response, &mut ctx).await.unwrap();
        assert_matches!(
            &ctx.published().login,
            Stage::Prompt { prompt, .. } if prompt.kind == PromptKind::Secret
        );

        greetd
            .answer_prompt(
                Answer {
                    text: Secret::from("hunter2"),
                },
                &mut ctx,
            )
            .await
            .unwrap();
        let response = poll_fn(|cx| greetd.connection.poll_response(cx)).await;
        greetd.answered(response, &mut ctx).await.unwrap();
        assert_eq!(
            ctx.published().login,
            Stage::Authenticated {
                user: UserName("alice".into())
            }
        );
        assert_eq!(quits.load(Ordering::SeqCst), 0);
        assert_eq!(
            fake.requests(),
            [
                json!({"type": "create_session", "username": "alice"}),
                json!({"type": "post_auth_message_response", "response": "hunter2"}),
            ]
        );
    }

    #[tokio::test]
    async fn without_a_socket_the_start_fails_as_unavailable() {
        let dir = TempDir::new().unwrap();
        let (_greetd, mut config, _quits) = fake(&dir);
        config.backends.greetd = None;
        let error = Greetd::start(&config, &mut Ctx::detached())
            .await
            .unwrap_err();
        assert_matches!(error, Error::NotUnderGreetd);
    }
}
