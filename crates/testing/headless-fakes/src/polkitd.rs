//! A fake polkitd on the system bus, as far as an authentication agent needs it: it takes the
//! agent's registration and unregistration, and the helper's `AuthenticationAgentResponse2`. It
//! asks the agent to authenticate when a command tells it to, as polkitd does for a program that
//! needs authorising (`pkexec`), and logs what the agent answers.
//!
//! `headless-fakes polkit COMMAND`:
//!
//! - `request [--detach] [--action ID] [--message TEXT] [--icon NAME] [--detail KEY=VALUE]…
//!   [--identity unix-user:UID|unix-group:GID]… [--cookie COOKIE]` calls the registered agent's
//!   `BeginAuthentication`; without options it asks as `pkexec true` does, for the caller's user.
//!   It waits for the agent's answer and prints it, or with `--detach` returns at once with the
//!   cookie, and the answer is in the log;
//! - `cancel [COOKIE]` calls the agent's `CancelAuthentication`, for every request still open when
//!   there is no cookie;
//! - `log` prints what the fake took and what the agent answered, `clear` forgets it.
//!
//! The real polkitd takes `AuthenticationAgentResponse2` from root only; this one takes it from
//! any peer of the session's private bus, which is what lets a fake helper approve a request here.

use std::collections::{HashMap, HashSet};

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tracing::info;
use zbus::fdo::DBusProxy;
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

use crate::Error;
use crate::bus::{self, Call, Method, Reply, Served, Spec, Tree};
use crate::control::{Fake, Part, Registry};

const POLKIT: &str = "org.freedesktop.PolicyKit1";
const PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY: &str = "org.freedesktop.PolicyKit1.Authority";
const AGENT: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";

/// The `[polkitd]` section: it has no keys, its presence starts the fake.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scenario {}

/// The registered agent: the connection and object that polkitd calls, and what it registered for.
#[derive(Debug, Clone)]
pub struct Agent {
    pub sender: String,
    pub path: String,
    pub session: String,
    pub locale: String,
}

/// The fake's state.
#[derive(Debug, Default)]
pub(crate) struct Model {
    agent: Option<Agent>,
    unregistered: u32,
    /// The cookies a helper reported success for.
    responses: HashSet<String>,
    /// The cookies the agent has not answered yet.
    open: Vec<String>,
    requests: u64,
    log: Vec<String>,
}

/// What `headless-fakes polkit request` asks for, sent to the running fake.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Request {
    pub detach: bool,
    pub action: Option<String>,
    pub message: Option<String>,
    pub icon: Option<String>,
    pub details: Vec<(String, String)>,
    /// `unix-user:UID` or `unix-group:GID`.
    pub identities: Vec<String>,
    pub cookie: Option<String>,
}

/// What the agent answered a `BeginAuthentication`.
pub type Answer = Result<(), zbus::Error>;

const METHODS: &[Method] = &[
    Method::new(
        AUTHORITY,
        "RegisterAuthenticationAgent",
        &["(sa{sv})", "s", "o"],
        &[],
    ),
    Method::new(
        AUTHORITY,
        "UnregisterAuthenticationAgent",
        &["(sa{sv})", "o"],
        &[],
    ),
    Method::new(
        AUTHORITY,
        "AuthenticationAgentResponse2",
        &["u", "s", "(sa{sv})"],
        &[],
    ),
];

pub(crate) async fn start(
    address: &str,
    scenario: Scenario,
    registry: &Registry,
) -> Result<(), Error> {
    let Scenario {} = scenario;
    let polkitd = Polkitd::start(address).await?;
    let served = Arc::clone(&polkitd.served);
    // an agent left registered by a shell that ended would refuse the next one
    served.restore_with(|model| *model = Model::default());
    let part = Arc::clone(&served) as Arc<dyn Part>;
    registry.register(Fake::new("polkit", vec![part]).with(move |op, args| {
        let served = Arc::clone(&served);
        async move { control(&served, &op, &args).await }
    }));
    Ok(())
}

/// A polkitd on the bus at an address, until the runtime that started it ends.
#[derive(Debug)]
pub struct Polkitd {
    served: Arc<Served<Model>>,
}

impl Polkitd {
    /// Connects to the bus at `address` and takes polkitd's name there, on the runtime this is
    /// called in.
    ///
    /// # Errors
    ///
    /// When the bus can't be reached or the name has an owner.
    pub async fn start(address: &str) -> Result<Self, Error> {
        let (connection, calls) = bus::connect(address).await?;
        let served = Served::new(
            connection,
            Model::default(),
            Spec {
                name: "polkitd",
                render,
                methods: METHODS,
                object_manager: None,
                quiet: &[],
                unannounced: &[],
            },
        );
        bus::serve(Arc::clone(&served), calls, call);
        served.own(POLKIT).await?;
        Ok(Self { served })
    }

    /// The agent registered last, until it unregisters.
    pub fn registration(&self) -> Option<Agent> {
        self.served.read(|model| model.agent.clone())
    }

    /// Leaves the bus as a polkitd that stops does: its name is released and its connection
    /// closed, so an agent following it sees the name go. Calls the fake had under way end.
    pub async fn stop(&self) {
        // a close that fails leaves a connection that is gone anyway
        let _closed = self.served.connection().clone().close().await;
    }

    /// How many times an agent has unregistered.
    pub fn unregistered(&self) -> u32 {
        self.served.read(|model| model.unregistered)
    }

    /// Asks the registered agent to authenticate, as polkitd does for a program that needs
    /// authorising: the answer the agent returns, which is the agent's own error when it refuses.
    ///
    /// # Errors
    ///
    /// When no agent is registered, or an identity isn't `unix-user:UID` or `unix-group:GID`.
    pub async fn begin(&self, request: Request) -> Result<(String, JoinHandle<Answer>), String> {
        begin(&self.served, request).await
    }

    /// Calls the registered agent's `CancelAuthentication`.
    ///
    /// # Errors
    ///
    /// When no agent is registered, or it refuses.
    pub async fn cancel(&self, cookie: &str) -> Result<(), String> {
        cancel(&self.served, cookie).await.map(drop)
    }
}

fn render(_model: &Model) -> Tree {
    let mut tree = Tree::default();
    tree.add(PATH, AUTHORITY, bus::Props::new());
    tree
}

async fn note(served: &Served<Model>, line: impl Into<String>) {
    let line = line.into();
    served.change(|model| model.log.push(line)).await;
}

type Subject = (String, HashMap<String, OwnedVariant>);

async fn call(served: Arc<Served<Model>>, call: Call) -> Reply {
    if call.interface != AUTHORITY {
        return call.unknown();
    }
    match call.member.as_str() {
        "RegisterAuthenticationAgent" => match registration(&call) {
            Ok((session, locale, path)) => {
                let sender = call.sender().unwrap_or_default();
                let taken = registered_elsewhere(&served, &sender).await;
                if taken {
                    note(
                        &served,
                        "RegisterAuthenticationAgent refused: an agent exists",
                    )
                    .await;
                    return call.fail(
                        "org.freedesktop.PolicyKit1.Error.Failed",
                        "An authentication agent already exists for the given subject",
                    );
                }
                note(&served, format!("RegisterAuthenticationAgent {path}")).await;
                served
                    .change(|model| {
                        model.agent = Some(Agent {
                            sender,
                            path,
                            session,
                            locale,
                        });
                    })
                    .await;
                info!(call = call.member, "polkitd: noted");
                call.done()
            }
            Err(reply) => reply,
        },
        "UnregisterAuthenticationAgent" => {
            note(&served, "UnregisterAuthenticationAgent").await;
            served
                .change(|model| {
                    model.agent = None;
                    model.unregistered += 1;
                })
                .await;
            info!(call = call.member, "polkitd: noted");
            call.done()
        }
        "AuthenticationAgentResponse2" => match call.args::<(u32, String, Subject)>() {
            Ok((uid, cookie, _identity)) => {
                note(
                    &served,
                    format!("AuthenticationAgentResponse2 {cookie} uid {uid}"),
                )
                .await;
                served
                    .change(|model| {
                        model.responses.insert(cookie);
                    })
                    .await;
                call.done()
            }
            Err(reply) => reply,
        },
        _ => call.unknown(),
    }
}

/// The session, locale and object path of a registration. The interface says `o` for the path;
/// polkitd 127 also takes the string the agent sends (`atria-polkit`'s `authority.rs`), which its
/// registration in the VM test shows, so the fake takes both.
fn registration(call: &Call) -> Result<(String, String, String), Reply> {
    let (subject, locale, path) = match call.args::<(Subject, String, OwnedObjectPath)>() {
        Ok((subject, locale, path)) => (subject, locale, path.to_string()),
        Err(object_path_failed) => match call.args::<(Subject, String, String)>() {
            Ok(arguments) => arguments,
            Err(_string_failed) => return Err(object_path_failed),
        },
    };
    let session = subject
        .1
        .get("session-id")
        .and_then(|id| id.downcast_ref::<&str>().ok())
        .map(str::to_owned)
        .unwrap_or_default();
    Ok((session, locale, path))
}

/// Whether another connection that is still on the bus is the registered agent.
async fn registered_elsewhere(served: &Served<Model>, sender: &str) -> bool {
    let Some(agent) = served.read(|model| model.agent.clone()) else {
        return false;
    };
    if agent.sender == sender {
        return false;
    }
    let Ok(bus) = DBusProxy::new(served.connection()).await else {
        return false;
    };
    let Ok(name) = zbus::names::BusName::try_from(agent.sender.as_str()) else {
        return false;
    };
    bus.name_has_owner(name).await.unwrap_or(false)
}

const USAGE: &str = "usage: polkit request [--detach] [--action ID] [--message TEXT] [--icon NAME] [--detail KEY=VALUE]… [--identity unix-user:UID|unix-group:GID]… [--cookie COOKIE] | cancel [COOKIE] | log | clear";

async fn control(served: &Arc<Served<Model>>, op: &str, args: &[String]) -> Result<String, String> {
    match op {
        "request" => ask(served, parse_request(args)?).await,
        "cancel" => cancel(served, &args.join(" ")).await,
        "clear" => {
            served
                .change(|model| {
                    model.log.clear();
                    model.responses.clear();
                })
                .await;
            Ok(String::new())
        }
        "log" => {
            let log = served.read(|model| model.log.clone());
            Ok(log.join("\n") + if log.is_empty() { "" } else { "\n" })
        }
        _ => Err(String::new()),
    }
}

fn agent(served: &Served<Model>) -> Result<Agent, String> {
    served
        .read(|model| model.agent.clone())
        .ok_or_else(|| "no authentication agent is registered".to_owned())
}

/// Calls the agent's `BeginAuthentication`, and waits for its answer unless the request is
/// detached.
async fn ask(served: &Arc<Served<Model>>, request: Request) -> Result<String, String> {
    let detach = request.detach;
    let (cookie, answer) = begin(served, request).await?;
    let served = Arc::clone(served);
    let report = {
        let cookie = cookie.clone();
        async move {
            let responded =
                |served: &Served<Model>| served.read(|model| model.responses.contains(&cookie));
            let text = match answer.await {
                Ok(Ok(())) if responded(&served) => "authorized".to_owned(),
                Ok(Ok(())) => {
                    "the agent returned without the helper reporting to polkitd".to_owned()
                }
                Ok(Err(error)) => format!("the agent refused: {error}"),
                Err(error) => format!("the request ended: {error}"),
            };
            note(&served, format!("answer {cookie}: {text}")).await;
            info!(cookie, answer = text, "polkitd: the agent answered");
            text
        }
    };
    if detach {
        tokio::spawn(report);
        return Ok(format!("{cookie}\n"));
    }
    Ok(format!("{}\n", report.await))
}

/// Calls the agent's `BeginAuthentication` on a task of its own: the cookie and the agent's
/// answer when it comes.
async fn begin(
    served: &Arc<Served<Model>>,
    request: Request,
) -> Result<(String, JoinHandle<Answer>), String> {
    let agent = agent(served)?;
    let number = served
        .change(|model| {
            model.requests += 1;
            model.requests
        })
        .await;
    let cookie = request.cookie.unwrap_or_else(|| format!("cookie-{number}"));
    let action = request
        .action
        .unwrap_or_else(|| "org.freedesktop.policykit.exec".to_owned());
    let message = request.message.unwrap_or_else(|| {
        "Authentication is needed to run `/usr/bin/true' as the super user".to_owned()
    });
    let details: HashMap<String, String> = request.details.into_iter().collect();
    let identities = request
        .identities
        .iter()
        .map(|identity| identity_value(identity))
        .collect::<Result<Vec<_>, _>>()?;
    note(served, format!("BeginAuthentication {cookie} {action}")).await;
    served.change(|model| model.open.push(cookie.clone())).await;
    info!(cookie, action, "polkitd: asking the agent");
    let body = (
        action,
        message,
        request.icon.unwrap_or_default(),
        details,
        cookie.clone(),
        identities,
    );
    let served = Arc::clone(served);
    let asked = cookie.clone();
    let answer = tokio::spawn(async move {
        let answer = served
            .connection()
            .call_method(
                Some(agent.sender.as_str()),
                agent.path.as_str(),
                Some(AGENT),
                "BeginAuthentication",
                &body,
            )
            .await
            .map(|_reply| ());
        served
            .change(|model| model.open.retain(|open| *open != asked))
            .await;
        answer
    });
    Ok((cookie, answer))
}

/// An identity as `BeginAuthentication` carries it: `unix-user` with a `uid`, `unix-group` with a
/// `gid`.
fn identity_value(identity: &str) -> Result<(String, HashMap<String, Variant<'static>>), String> {
    let bad = || format!("an identity is unix-user:UID or unix-group:GID, not {identity}");
    let (kind, number) = identity.split_once(':').ok_or_else(bad)?;
    let key = match kind {
        "unix-user" => "uid",
        "unix-group" => "gid",
        _ => return Err(bad()),
    };
    let number: u32 = number.parse().map_err(|_invalid| bad())?;
    Ok((
        kind.to_owned(),
        HashMap::from([(key.to_owned(), Variant::from(number))]),
    ))
}

/// Cancels the request of `cookie`, or every open one when `cookie` is empty.
async fn cancel(served: &Arc<Served<Model>>, cookie: &str) -> Result<String, String> {
    let agent = agent(served)?;
    let cookies = if cookie.is_empty() {
        let open = served.read(|model| model.open.clone());
        if open.is_empty() {
            return Err("no request is open".to_owned());
        }
        open
    } else {
        vec![cookie.to_owned()]
    };
    for cookie in cookies {
        note(served, format!("CancelAuthentication {cookie}")).await;
        served
            .connection()
            .call_method(
                Some(agent.sender.as_str()),
                agent.path.as_str(),
                Some(AGENT),
                "CancelAuthentication",
                &(cookie.as_str(),),
            )
            .await
            .map_err(|error| format!("the agent refused: {error}"))?;
    }
    Ok(String::new())
}

/// The options of `request`; what they leave out is `pkexec true` for the calling user.
fn parse_request(options: &[String]) -> Result<Request, String> {
    let mut request = Request::default();
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let mut value = || {
            options
                .next()
                .cloned()
                .ok_or_else(|| format!("{option} needs a value"))
        };
        match option.as_str() {
            "--detach" => request.detach = true,
            "--action" => request.action = Some(value()?),
            "--message" => request.message = Some(value()?),
            "--icon" => request.icon = Some(value()?),
            "--cookie" => request.cookie = Some(value()?),
            "--identity" => request.identities.push(value()?),
            "--detail" => {
                let detail = value()?;
                let (key, text) = detail
                    .split_once('=')
                    .ok_or_else(|| format!("a detail is KEY=VALUE, not {detail}"))?;
                request.details.push((key.to_owned(), text.to_owned()));
            }
            other => return Err(format!("unknown option {other}: {USAGE}")),
        }
    }
    if request.details.is_empty() {
        request.details = vec![
            ("program".to_owned(), "/usr/bin/true".to_owned()),
            ("command_line".to_owned(), "true".to_owned()),
        ];
    }
    if request.identities.is_empty() {
        let uid = rustix::process::getuid().as_raw();
        request.identities.push(format!("unix-user:{uid}"));
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    /// The command line of a request with the options the test sets.
    fn request_words(request: &Request) -> Vec<String> {
        let mut words = Vec::new();
        if request.detach {
            words.push("--detach".to_owned());
        }
        if let Some(cookie) = &request.cookie {
            words.extend(["--cookie".to_owned(), cookie.clone()]);
        }
        words
    }

    #[test]
    fn a_request_without_options_is_pkexec_true_for_the_caller() {
        let request = parse_request(&[]).unwrap();
        assert!(!request.detach);
        assert_eq!(
            request.details[0],
            ("program".into(), "/usr/bin/true".into())
        );
        assert_eq!(request.identities.len(), 1);
        assert!(request.identities[0].starts_with("unix-user:"));
    }

    #[test]
    fn options_set_what_they_name() {
        let request = parse_request(&words(
            "--detach --action a.b --detail k=v=w --identity unix-group:7 --cookie c",
        ))
        .unwrap();
        assert!(request.detach);
        assert_eq!(request.action.as_deref(), Some("a.b"));
        assert_eq!(request.details, [("k".to_owned(), "v=w".to_owned())]);
        assert_eq!(request.identities, ["unix-group:7"]);
        assert_eq!(request.cookie.as_deref(), Some("c"));
        assert!(parse_request(&words("--detail novalue")).is_err());
        assert!(parse_request(&words("--bogus")).is_err());
        assert!(parse_request(&words("--action")).is_err());
    }

    /// An agent that registers, holds every request and reports the cookies it is told to cancel.
    async fn agent_that_holds(
        address: &str,
    ) -> (
        zbus::Connection,
        tokio::sync::mpsc::UnboundedReceiver<String>,
    ) {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .unwrap();
        let mut calls = zbus::MessageStream::from(&connection);
        let (cancelled, seen) = tokio::sync::mpsc::unbounded_channel();
        let served = connection.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = bus::next(&mut calls).await {
                let header = message.header();
                if header.member().map(zbus::names::MemberName::as_str)
                    == Some("CancelAuthentication")
                {
                    let cookie: String = message.body().deserialize().unwrap();
                    let reply = zbus::Message::method_return(&header).build(&()).unwrap();
                    served.send(&reply).await.unwrap();
                    cancelled.send(cookie).unwrap();
                }
            }
        });
        let subject: Subject = (
            "unix-session".to_owned(),
            HashMap::from([(
                "session-id".to_owned(),
                Variant::from("1").try_into().unwrap(),
            )]),
        );
        connection
            .call_method(
                Some(POLKIT),
                PATH,
                Some(AUTHORITY),
                "RegisterAuthenticationAgent",
                &(subject, "en_US", "/agent"),
            )
            .await
            .unwrap();
        (connection, seen)
    }

    #[tokio::test]
    async fn cancel_without_a_cookie_cancels_the_open_requests() {
        let bus = atria_test_support::PrivateBus::start();
        let polkitd = Polkitd::start(&bus.address).await.unwrap();
        let (_agent, mut cancelled) = agent_that_holds(&bus.address).await;
        let served = &polkitd.served;
        assert!(cancel(served, "").await.is_err(), "nothing is open yet");

        let detached = Request {
            detach: true,
            ..Request::default()
        };
        let first = control(served, "request", &request_words(&detached))
            .await
            .unwrap();
        assert_eq!(first, "cookie-1\n", "a detached request prints its cookie");
        let second = Request {
            cookie: Some("two".to_owned()),
            ..detached
        };
        control(served, "request", &request_words(&second))
            .await
            .unwrap();

        control(served, "cancel", &[]).await.unwrap();
        let mut seen = vec![
            cancelled.recv().await.unwrap(),
            cancelled.recv().await.unwrap(),
        ];
        seen.sort();
        assert_eq!(seen, ["cookie-1", "two"]);

        control(served, "cancel", &words("two")).await.unwrap();
        assert_eq!(cancelled.recv().await.as_deref(), Some("two"));
    }

    #[test]
    fn identities_are_users_and_groups_by_number() {
        assert!(identity_value("unix-user:1000").is_ok());
        assert!(identity_value("unix-group:10").is_ok());
        assert!(identity_value("unix-user:root").is_err());
        assert!(identity_value("netgroup:x").is_err());
    }
}
