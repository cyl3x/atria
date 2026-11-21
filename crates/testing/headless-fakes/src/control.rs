//! The control socket of the fakes, `<session>/runtime/fakes.sock`, and what a request on it does.
//!
//! One request per connection: one JSON object, then the end of the stream; the reply is one JSON
//! object, `{"ok": …}` or `{"error": "…"}`. A request names the fake and an op:
//!
//! - `{"fake": "upower", "op": "calls"}`: the calls the fake took, oldest first, each
//!   `{"seq", "sender", "path", "interface", "member", "args"}` with the arguments as JSON (a D-Bus
//!   value as the JSON value of its type, a dictionary as an object, a structure as an array). The
//!   log keeps the last 1000. `clear_calls` forgets them.
//! - `{"fake": "upower", "op": "fail", "member": "Get", "property": "Percentage", "error":
//!   "org.freedesktop.DBus.Error.Failed", "message": "…", "times": 2}`: answers the next calls of
//!   `member` with that error (a method's name; `Get` or `Set` with the optional `property`, for a
//!   property's). `times` is a count, `"once"` (the default) or `"always"`. A fake that isn't on a
//!   bus takes `error` as its protocol's own error, as each module says.
//! - `{"fake": "upower", "op": "delay", "member": "CanSuspend", "ms": 500, "times": "always"}`:
//!   holds the replies back. Together with a `fail` on the same member, the call waits and then
//!   fails.
//! - `clear_faults` removes both kinds.
//! - `vanish` releases the well-known names of a bus fake, and calls to its connection fail with
//!   `ServiceUnknown` as the bus answers for a daemon that is gone, so a service sees
//!   `NameOwnerChanged` as for a daemon that stopped; `back` takes the names again, with the
//!   same state.
//! - `reset` puts the fake back to its scenario's state: its model, its log, its faults, and its
//!   names if it vanished. `{"fake": "all", "op": "reset"}` does it for every fake.
//! - Any other op is the fake's own, with the words after it as `args`:
//!   `{"fake": "upower", "op": "set", "args": ["42", "discharging"]}`. The reply's `ok` is
//!   the text it prints.
//!
//! `headless-fakes FAKE OP [WORDS]…` is the same as a command line: it builds the request from its
//! words (`fail MEMBER ERROR MESSAGE [TIMES]`, `delay MEMBER MS [TIMES]`; a property's member is
//! written `Get:Percentage`) and prints the reply.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::{Read as _, Write as _};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use std::{fs, io};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixListener;

use crate::Error;
use crate::faults::{Action, Fault, Tape, Times};

/// A future a fake answers with.
pub(crate) type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The socket of the session's fakes.
pub(crate) fn socket(session: &Path) -> PathBuf {
    session.join("runtime/fakes.sock")
}

/// One connection of a fake to its transport: what the generic ops act on.
pub(crate) trait Part: Send + Sync {
    fn tape(&self) -> &Tape;
    /// Releases the names; an error for a fake that has none.
    fn vanish(&self) -> Boxed<'_, Result<(), String>>;
    fn back(&self) -> Boxed<'_, Result<(), String>>;
    /// Puts the model back to the scenario's.
    fn reset(&self) -> Boxed<'_, ()>;
    /// Each `(name, path, interface, member)` a call to this connection can be, for the test that every
    /// one of them takes a fault.
    #[cfg(test)]
    fn handled(&self) -> Vec<(String, String, String, String)> {
        Vec::new()
    }
}

/// A fake that isn't on a bus: its record and faults, and what resets it. It has no name to
/// release, so it can't vanish.
pub(crate) struct Plain {
    name: &'static str,
    tape: Arc<Tape>,
    reset: Box<dyn Fn() -> Boxed<'static, ()> + Send + Sync>,
}

impl Plain {
    pub(crate) fn new<R>(
        name: &'static str,
        tape: Arc<Tape>,
        reset: impl Fn() -> R + Send + Sync + 'static,
    ) -> Arc<Self>
    where
        R: Future<Output = ()> + Send + 'static,
    {
        Arc::new(Self {
            name,
            tape,
            reset: Box::new(move || Box::pin(reset())),
        })
    }
}

impl Part for Plain {
    fn tape(&self) -> &Tape {
        &self.tape
    }

    fn vanish(&self) -> Boxed<'_, Result<(), String>> {
        Box::pin(async move { Err(format!("{} has no bus name to release", self.name)) })
    }

    fn back(&self) -> Boxed<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn reset(&self) -> Boxed<'_, ()> {
        (self.reset)()
    }
}

/// A fake's own ops: the op and the words after it.
type Own = Box<dyn Fn(&str, &[String]) -> Boxed<'static, Result<String, String>> + Send + Sync>;

/// A running fake: its connections, and the ops that are its own.
pub(crate) struct Fake {
    name: &'static str,
    parts: Vec<Arc<dyn Part>>,
    own: Own,
}

impl std::fmt::Debug for Fake {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Fake")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Fake {
    pub(crate) fn new(name: &'static str, parts: Vec<Arc<dyn Part>>) -> Self {
        Self {
            name,
            parts,
            own: Box::new(|_, _| Box::pin(async { Err(String::new()) })),
        }
    }

    /// The ops of the fake itself.
    pub(crate) fn with<F, R>(mut self, own: F) -> Self
    where
        F: Fn(String, Vec<String>) -> R + Send + Sync + 'static,
        R: Future<Output = Result<String, String>> + Send + 'static,
    {
        self.own = Box::new(move |op, args| Box::pin(own(op.to_owned(), args.to_vec())));
        self
    }

    /// Like [`Self::with`] for ops that take no time.
    pub(crate) fn with_sync<F>(self, own: F) -> Self
    where
        F: Fn(&str, &[String]) -> Result<String, String> + Send + Sync + 'static,
    {
        let own = Arc::new(own);
        self.with(move |op, args| {
            let own = Arc::clone(&own);
            async move { own(&op, &args) }
        })
    }

    async fn reset(&self) -> Result<(), String> {
        for part in &self.parts {
            part.tape().clear_calls();
            part.tape().clear_faults();
            // a fake that has no names can't have vanished
            part.back().await.unwrap_or_default();
            part.reset().await;
        }
        Ok(())
    }

    async fn handle(&self, op: &str, request: &Map<String, Value>) -> Result<Value, String> {
        match op {
            "calls" => {
                let mut calls: Vec<_> = self
                    .parts
                    .iter()
                    .flat_map(|part| part.tape().calls())
                    .collect();
                calls.sort_by_key(|call| call.seq);
                serde_json::to_value(calls).map_err(|error| error.to_string())
            }
            "clear_calls" => {
                self.parts.iter().for_each(|part| part.tape().clear_calls());
                Ok(Value::Null)
            }
            "fail" => Ok(self.add(&fault(request, FaultKind::Fail)?)),
            "delay" => Ok(self.add(&fault(request, FaultKind::Delay)?)),
            "clear_faults" => {
                self.parts
                    .iter()
                    .for_each(|part| part.tape().clear_faults());
                Ok(Value::Null)
            }
            "vanish" => {
                for part in &self.parts {
                    part.vanish().await?;
                }
                Ok(Value::Null)
            }
            "back" => {
                for part in &self.parts {
                    part.back().await?;
                }
                Ok(Value::Null)
            }
            "reset" => self.reset().await.map(|()| Value::Null),
            own => {
                let args = strings(request.get("args"))?;
                match (self.own)(own, &args).await {
                    Ok(text) => Ok(Value::String(text)),
                    Err(message) if message.is_empty() => Err(format!(
                        "{} has no op `{own}`; the ones every fake has are calls, clear_calls, \
                         fail, delay, clear_faults, vanish, back and reset",
                        self.name
                    )),
                    Err(message) => Err(message),
                }
            }
        }
    }

    fn add(&self, fault: &Fault) -> Value {
        for part in &self.parts {
            part.tape().add(fault.clone());
        }
        Value::Null
    }
}

#[derive(Clone, Copy)]
enum FaultKind {
    Fail,
    Delay,
}

fn text<'r>(request: &'r Map<String, Value>, key: &str) -> Result<&'r str, String> {
    match request.get(key) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text),
        Some(_) => Err(format!("`{key}` is a non-empty string")),
        None => Err(format!("the request has no `{key}`")),
    }
}

fn strings(value: Option<&Value>) -> Result<Vec<String>, String> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                other => Err(format!("`args` holds strings, not {other}")),
            })
            .collect(),
        Some(other) => Err(format!("`args` is an array of strings, not {other}")),
    }
}

fn fault(request: &Map<String, Value>, kind: FaultKind) -> Result<Fault, String> {
    let member = text(request, "member")?.to_owned();
    let property = match request.get("property") {
        None | Some(Value::Null) => None,
        Some(_) => Some(text(request, "property")?.to_owned()),
    };
    if property.is_some() && !matches!(member.as_str(), "Get" | "Set") {
        return Err("`property` goes with the member `Get` or `Set`".to_owned());
    }
    let times = Times::parse(request.get("times"))?;
    let action = match kind {
        FaultKind::Fail => Action::Fail {
            error: text(request, "error")?.to_owned(),
            message: match request.get("message") {
                None => String::new(),
                Some(Value::String(message)) => message.clone(),
                Some(other) => return Err(format!("`message` is a string, not {other}")),
            },
        },
        FaultKind::Delay => {
            let ms = request
                .get("ms")
                .and_then(Value::as_u64)
                .ok_or_else(|| "`ms` is a number of milliseconds".to_owned())?;
            Action::Delay(Duration::from_millis(ms))
        }
    };
    Ok(Fault {
        member,
        property,
        action,
        times,
    })
}

/// The fakes of a session by name.
#[derive(Debug, Default)]
pub(crate) struct Registry {
    fakes: Mutex<BTreeMap<&'static str, Arc<Fake>>>,
}

impl Registry {
    pub(crate) fn register(&self, fake: Fake) {
        self.fakes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(fake.name, Arc::new(fake));
    }

    /// The connections of a fake.
    #[cfg(test)]
    pub(crate) fn parts(&self, name: &str) -> Vec<Arc<dyn Part>> {
        self.find(name)
            .unwrap_or_default()
            .iter()
            .flat_map(|fake| fake.parts.clone())
            .collect()
    }

    fn find(&self, name: &str) -> Result<Vec<Arc<Fake>>, String> {
        let fakes = self.fakes.lock().unwrap_or_else(PoisonError::into_inner);
        if name == "all" {
            return Ok(fakes.values().cloned().collect());
        }
        fakes
            .get(name)
            .map(|fake| vec![Arc::clone(fake)])
            .ok_or_else(|| {
                let running: Vec<&str> = fakes.keys().copied().collect();
                format!("no fake {name}; running: {}", running.join(", "))
            })
    }

    /// The reply to `request`, as a JSON text.
    pub(crate) async fn answer(&self, request: &str) -> String {
        match self.handle(request).await {
            Ok(ok) => json!({ "ok": ok }),
            Err(error) => json!({ "error": error }),
        }
        .to_string()
    }

    async fn handle(&self, request: &str) -> Result<Value, String> {
        let Value::Object(request) = serde_json::from_str(request)
            .map_err(|error| format!("the request is not JSON: {error}"))?
        else {
            return Err("the request is a JSON object".to_owned());
        };
        let (name, op) = (text(&request, "fake")?, text(&request, "op")?);
        if name == "all" && op != "reset" {
            return Err("`all` takes the op `reset` only".to_owned());
        }
        let fakes = self.find(name)?;
        if name == "all" {
            for fake in fakes {
                fake.reset().await?;
            }
            return Ok(Value::Null);
        }
        match fakes.first() {
            Some(fake) => fake.handle(op, &request).await,
            None => Err(format!("no fake {name}")),
        }
    }
}

/// A listener on `path`, which a socket of an earlier run no longer holds.
pub(crate) fn bind(path: &Path) -> Result<UnixListener, Error> {
    let listen = |source| Error::Listen {
        path: path.to_owned(),
        source,
    };
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(listen(error)),
        _ => {}
    }
    UnixListener::bind(path).map_err(listen)
}

/// Answers each request on `path` from `registry`.
pub(crate) fn listen(path: &Path, registry: Arc<Registry>) -> Result<(), Error> {
    let listener = bind(path)?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move {
                let mut request = String::new();
                if stream.read_to_string(&mut request).await.is_err() {
                    return;
                }
                let reply = registry.answer(&request).await;
                // the client may have gone; there's nobody to tell
                stream.write_all(reply.as_bytes()).await.unwrap_or_default();
            });
        }
    });
    Ok(())
}

/// Sends `request` to the fakes on `path` and returns the `ok` of the reply.
///
/// # Errors
///
/// When the socket can't be reached, or the fakes refuse.
pub(crate) fn ask(fake: &str, path: &Path, request: &Value) -> Result<Value, Error> {
    let control = |source| Error::Control {
        fake: fake.to_owned(),
        path: path.to_owned(),
        source,
    };
    let mut stream = UnixStream::connect(path).map_err(control)?;
    stream
        .write_all(request.to_string().as_bytes())
        .map_err(control)?;
    stream.shutdown(Shutdown::Write).map_err(control)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).map_err(control)?;
    let refused = |message: String| Error::Refused {
        fake: fake.to_owned(),
        message,
    };
    match serde_json::from_str::<Value>(&reply) {
        Ok(Value::Object(mut reply)) => match (reply.remove("ok"), reply.remove("error")) {
            (Some(ok), _) => Ok(ok),
            (None, Some(Value::String(message))) => Err(refused(message)),
            _ => Err(refused(format!("an unreadable reply: {reply:?}"))),
        },
        _ => Err(refused(format!("an unreadable reply: {reply}"))),
    }
}

/// The request for `headless-fakes WORDS…`.
///
/// # Errors
///
/// When the words are no fake and op, or the words of `fail` or `delay` don't fit.
pub(crate) fn command_line(words: &[String]) -> Result<Value, Error> {
    let [fake, op, rest @ ..] = words else {
        return Err(Error::Usage);
    };
    let mut request = Map::new();
    let times = |request: &mut Map<String, Value>, words: &[String]| {
        if let Some(word) = words.first() {
            request.insert("times".to_owned(), times_word(word));
        }
    };
    let set = |request: &mut Map<String, Value>, key: &str, value: Value| {
        request.insert(key.to_owned(), value);
    };
    let member = |request: &mut Map<String, Value>, name: &str| match name.split_once(':') {
        Some((name, property)) => {
            request.insert("member".to_owned(), json!(name));
            request.insert("property".to_owned(), json!(property));
        }
        None => {
            request.insert("member".to_owned(), json!(name));
        }
    };
    match (op.as_str(), rest) {
        ("fail", [name, error, message, rest @ ..]) if rest.len() <= 1 => {
            member(&mut request, name);
            set(&mut request, "error", json!(error));
            set(&mut request, "message", json!(message));
            times(&mut request, rest);
        }
        ("delay", [name, ms, rest @ ..]) if rest.len() <= 1 => {
            let ms: u64 = ms.parse().map_err(|_invalid| Error::Usage)?;
            member(&mut request, name);
            set(&mut request, "ms", json!(ms));
            times(&mut request, rest);
        }
        ("fail" | "delay", _) => return Err(Error::Usage),
        _ => {
            set(&mut request, "args", json!(rest));
        }
    }
    set(&mut request, "fake", json!(fake));
    set(&mut request, "op", json!(op));
    Ok(Value::Object(request))
}

/// A count as a number, `once` and `always` as they are.
fn times_word(word: &str) -> Value {
    word.parse::<u64>()
        .map_or_else(|_word| json!(word), |count| json!(count))
}

/// [`ask`] for the command line's words, with the reply printed as the client's output.
///
/// # Errors
///
/// As [`ask`], and when stdout can't be written.
pub(crate) fn run(session: &Path, words: &[String]) -> Result<(), Error> {
    let request = command_line(words)?;
    let fake = words.first().map_or("", String::as_str);
    let path = socket(session);
    let reply = ask(fake, &path, &request)?;
    let text = match reply {
        Value::Null => String::new(),
        Value::String(text) => text,
        other => format!("{other}\n"),
    };
    write!(io::stdout(), "{text}").map_err(|source| Error::Control {
        fake: fake.to_owned(),
        path,
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::faults::Record;

    /// A fake without a bus that counts what the generic ops do.
    #[derive(Debug, Default)]
    struct Counting {
        tape: Tape,
        resets: AtomicU32,
        vanished: AtomicU32,
    }

    impl Part for Counting {
        fn tape(&self) -> &Tape {
            &self.tape
        }

        fn vanish(&self) -> Boxed<'_, Result<(), String>> {
            Box::pin(async {
                self.vanished.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
        }

        fn back(&self) -> Boxed<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn reset(&self) -> Boxed<'_, ()> {
            Box::pin(async {
                self.resets.fetch_add(1, Ordering::Relaxed);
            })
        }
    }

    fn registry() -> (Registry, Arc<Counting>) {
        let part = Arc::new(Counting::default());
        let registry = Registry::default();
        let parts: Vec<Arc<dyn Part>> = vec![Arc::clone(&part) as Arc<dyn Part>];
        registry.register(Fake::new("thing", parts).with_sync(|op, args| match op {
            "echo" => Ok(args.join(" ")),
            "bad" => Err("it is bad".to_owned()),
            _ => Err(String::new()),
        }));
        (registry, part)
    }

    async fn ask_registry(registry: &Registry, request: &str) -> Value {
        serde_json::from_str(&registry.answer(request).await).unwrap()
    }

    #[tokio::test]
    async fn an_op_of_the_fake_gets_its_words_and_answers_with_text() {
        let (registry, _) = registry();
        let reply = ask_registry(
            &registry,
            r#"{"fake":"thing","op":"echo","args":["a","b c"]}"#,
        )
        .await;
        assert_eq!(reply, json!({"ok": "a b c"}));
        let reply = ask_registry(&registry, r#"{"fake":"thing","op":"bad"}"#).await;
        assert_eq!(reply, json!({"error": "it is bad"}));
    }

    #[tokio::test]
    async fn bad_requests_are_refused_with_a_message() {
        let (registry, _) = registry();
        let cases = [
            ("not json", "the request is not JSON"),
            ("[1]", "the request is a JSON object"),
            ("{}", "the request has no `fake`"),
            (r#"{"fake":"thing"}"#, "the request has no `op`"),
            (
                r#"{"fake":"nope","op":"calls"}"#,
                "no fake nope; running: thing",
            ),
            (
                r#"{"fake":"thing","op":"dance"}"#,
                "thing has no op `dance`",
            ),
            (
                r#"{"fake":"all","op":"calls"}"#,
                "`all` takes the op `reset` only",
            ),
            (
                r#"{"fake":"thing","op":"echo","args":"x"}"#,
                "`args` is an array of strings",
            ),
            (
                r#"{"fake":"thing","op":"echo","args":[1]}"#,
                "`args` holds strings",
            ),
            (
                r#"{"fake":"thing","op":"fail"}"#,
                "the request has no `member`",
            ),
            (
                r#"{"fake":"thing","op":"fail","member":"M"}"#,
                "the request has no `error`",
            ),
            (
                r#"{"fake":"thing","op":"fail","member":"M","error":"E","times":0}"#,
                "times is a count above 0",
            ),
            (
                r#"{"fake":"thing","op":"fail","member":"M","error":"E","property":"P"}"#,
                "`property` goes with the member `Get` or `Set`",
            ),
            (
                r#"{"fake":"thing","op":"delay","member":"M"}"#,
                "`ms` is a number of milliseconds",
            ),
        ];
        for (request, message) in cases {
            let reply = ask_registry(&registry, request).await;
            let error = reply["error"].as_str().unwrap_or_default();
            assert!(error.contains(message), "{request}: {reply}");
        }
    }

    #[tokio::test]
    async fn the_generic_ops_act_on_the_tape_and_the_part() {
        let (registry, part) = registry();
        part.tape.record(Record::request("Call", json!(["x"])));
        let calls = ask_registry(&registry, r#"{"fake":"thing","op":"calls"}"#).await;
        assert_eq!(calls["ok"][0]["member"], "Call");
        assert_eq!(calls["ok"][0]["args"], json!(["x"]));

        let set = r#"{"fake":"thing","op":"fail","member":"Call","error":"E","times":"always"}"#;
        assert_eq!(ask_registry(&registry, set).await, json!({"ok": null}));
        assert!(part.tape.has_faults());
        ask_registry(&registry, r#"{"fake":"thing","op":"vanish"}"#).await;
        assert_eq!(part.vanished.load(Ordering::Relaxed), 1);

        ask_registry(&registry, r#"{"fake":"all","op":"reset"}"#).await;
        assert_eq!(part.resets.load(Ordering::Relaxed), 1);
        assert_eq!(part.tape.calls().len(), 0);
        assert!(!part.tape.has_faults());
    }

    #[test]
    fn the_command_line_becomes_a_request() {
        let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(
            command_line(&words("upower set 42 discharging")).unwrap(),
            json!({"fake": "upower", "op": "set", "args": ["42", "discharging"]})
        );
        assert_eq!(
            command_line(&words("logind fail Suspend org.E nope 3")).unwrap(),
            json!({"fake": "logind", "op": "fail", "member": "Suspend", "error": "org.E",
                   "message": "nope", "times": 3})
        );
        assert_eq!(
            command_line(&words("upower delay Get:Percentage 40 always")).unwrap(),
            json!({"fake": "upower", "op": "delay", "member": "Get", "property": "Percentage",
                   "ms": 40, "times": "always"})
        );
        assert!(command_line(&words("upower")).is_err());
        assert!(command_line(&words("upower fail Suspend")).is_err());
        assert!(command_line(&words("upower delay Suspend soon")).is_err());
    }

    #[tokio::test]
    async fn a_request_over_the_socket_is_answered_and_a_refusal_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("fakes.sock");
        let (registry, _) = registry();
        listen(&path, Arc::new(registry)).unwrap();

        let client = path.clone();
        let (echoed, refused) = atria_core::spawn_blocking(move || {
            (
                ask(
                    "thing",
                    &client,
                    &json!({"fake": "thing", "op": "echo", "args": ["hi"]}),
                ),
                ask("thing", &client, &json!({"fake": "thing", "op": "bad"})),
            )
        })
        .await
        .unwrap();
        assert_eq!(echoed.unwrap(), json!("hi"));
        match refused.unwrap_err() {
            Error::Refused { fake, message } => {
                assert_eq!((fake.as_str(), message.as_str()), ("thing", "it is bad"));
            }
            other => panic!("not a refusal: {other}"),
        }
    }
}
