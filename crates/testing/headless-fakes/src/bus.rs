//! What every fake daemon shares. A daemon renders its model into a [`Tree`] of objects,
//! interfaces, and properties; [`Served`] answers `Get`, `GetAll`, `Introspect`, and
//! `GetManagedObjects` from it, and [`Served::change`] renders it again and announces the
//! difference with `PropertiesChanged`, `InterfacesAdded`, and `InterfacesRemoved`, as the real
//! daemons do. Every other call goes to the daemon's handler. The daemons' own signals and their
//! behaviour are theirs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Display;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_core::Stream;
use serde::Serialize;
use serde_json::Value as Json;
use tracing::{debug, warn};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::message::Type;
use zbus::wire::DynamicDeserialize;
use zbus::{Connection, DynamicType, Message, MessageStream, ObjectPath, Structure, Variant};

use crate::Error;
use crate::control::{Boxed, Part};
use crate::faults::{Record, Tape};

pub(crate) const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
const PEER: &str = "org.freedesktop.DBus.Peer";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const SERVICE_UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const UNKNOWN_INTERFACE: &str = "org.freedesktop.DBus.Error.UnknownInterface";
const UNKNOWN_PROPERTY: &str = "org.freedesktop.DBus.Error.UnknownProperty";
pub(crate) const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
pub(crate) const FAILED: &str = "org.freedesktop.DBus.Error.Failed";

/// An interface's properties by name.
pub(crate) type Props = BTreeMap<String, Variant<'static>>;

/// A daemon's objects: path, then interface, then its properties.
#[derive(Debug, Default)]
pub(crate) struct Tree(BTreeMap<String, BTreeMap<String, Props>>);

impl Tree {
    pub(crate) fn add(&mut self, path: &str, interface: &str, props: Props) {
        self.0
            .entry(path.to_owned())
            .or_default()
            .insert(interface.to_owned(), props);
    }
}

/// Properties from a list, for [`Tree::add`].
pub(crate) fn props<const N: usize>(entries: [(&str, Variant<'static>); N]) -> Props {
    entries
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// An object path as a property value or argument; `/`, which daemons use for "none", for a
/// path that isn't one.
pub(crate) fn object_path(path: &str) -> ObjectPath<'static> {
    ObjectPath::try_from(path.to_owned()).unwrap_or_else(|_invalid| {
        debug!(path, "not an object path, sent as /");
        ObjectPath::from_static_str_unchecked("/")
    })
}

pub(crate) fn path_value(path: &str) -> Variant<'static> {
    Variant::from(object_path(path))
}

pub(crate) fn paths_value<'a>(paths: impl IntoIterator<Item = &'a str>) -> Variant<'static> {
    Variant::from(paths.into_iter().map(object_path).collect::<Vec<_>>())
}

/// A method as `Introspect` lists it: the signature of each argument in and out.
#[derive(Debug)]
pub(crate) struct Method {
    pub(crate) interface: &'static str,
    pub(crate) name: &'static str,
    pub(crate) input: &'static [&'static str],
    pub(crate) output: &'static [&'static str],
}

impl Method {
    pub(crate) const fn new(
        interface: &'static str,
        name: &'static str,
        input: &'static [&'static str],
        output: &'static [&'static str],
    ) -> Self {
        Self {
            interface,
            name,
            input,
            output,
        }
    }
}

/// A serde default for a scenario flag that is on unless the file says otherwise.
pub(crate) const fn yes() -> bool {
    true
}

/// How a daemon is served.
#[derive(Debug)]
pub(crate) struct Spec<M> {
    /// What logs call it.
    pub(crate) name: &'static str,
    pub(crate) render: fn(&M) -> Tree,
    pub(crate) methods: &'static [Method],
    /// Where its `org.freedesktop.DBus.ObjectManager` is, if it has one.
    pub(crate) object_manager: Option<&'static str>,
    /// Interfaces whose changes go out as signals of their own rather than `PropertiesChanged`.
    pub(crate) quiet: &'static [&'static str],
    /// Properties that change all the time and are read rather than announced (MPRIS's
    /// `Position`).
    pub(crate) unannounced: &'static [&'static str],
}

/// What puts a model back to its scenario's state.
type Restore<M> = Box<dyn Fn(&mut M) + Send + Sync>;

/// A daemon on its own connection: its model, and the tree it last announced.
pub(crate) struct Served<M> {
    spec: Spec<M>,
    connection: Connection,
    model: Mutex<M>,
    /// Held while a change is announced, so announcements go out in the order of the changes.
    shown: tokio::sync::Mutex<Tree>,
    /// The calls taken and the faults a test set.
    tape: Tape,
    /// The well-known names taken, for `vanish` and `back`.
    names: Mutex<Vec<String>>,
    /// Set while the daemon has left the bus: calls to its connection fail with `ServiceUnknown`.
    vanished: AtomicBool,
    restore: Mutex<Option<Restore<M>>>,
}

impl<M> std::fmt::Debug for Served<M> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Served")
            .field("daemon", &self.spec.name)
            .finish_non_exhaustive()
    }
}

impl<M: Send + 'static> Served<M> {
    pub(crate) fn new(connection: Connection, model: M, spec: Spec<M>) -> Arc<Self> {
        let shown = (spec.render)(&model);
        Arc::new(Self {
            spec,
            connection,
            model: Mutex::new(model),
            shown: tokio::sync::Mutex::new(shown),
            tape: Tape::default(),
            names: Mutex::new(Vec::new()),
            vanished: AtomicBool::new(false),
            restore: Mutex::new(None),
        })
    }

    /// Takes `name` for good (see [`own`]) and remembers it for [`Part::vanish`].
    pub(crate) async fn own(&self, name: &str) -> Result<(), Error> {
        own(&self.connection, name).await?;
        self.names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name.to_owned());
        Ok(())
    }

    /// Whether the daemon has left the bus.
    pub(crate) fn vanished(&self) -> bool {
        self.vanished.load(Ordering::SeqCst)
    }

    /// What `reset` puts the model back with: the scenario's state, or the state of it that a test
    /// can change.
    pub(crate) fn restore_with(&self, restore: impl Fn(&mut M) + Send + Sync + 'static) {
        *self.restore.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(restore));
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    fn lock(&self) -> MutexGuard<'_, M> {
        self.model.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn read<R>(&self, read: impl FnOnce(&M) -> R) -> R {
        read(&self.lock())
    }

    fn render(&self) -> Tree {
        (self.spec.render)(&self.lock())
    }

    /// Changes the model and announces on the bus what that changed.
    pub(crate) async fn change<R>(&self, change: impl FnOnce(&mut M) -> R) -> R {
        let mut shown = self.shown.lock().await;
        let (result, tree) = {
            let mut model = self.lock();
            let result = change(&mut model);
            (result, (self.spec.render)(&model))
        };
        self.announce(&shown, &tree).await;
        *shown = tree;
        result
    }

    /// Changes the model and announces nothing yet: the next [`Self::change`] announces it with
    /// whatever it changes itself.
    pub(crate) async fn change_unannounced<R>(&self, change: impl FnOnce(&mut M) -> R) -> R {
        let _shown = self.shown.lock().await;
        change(&mut self.lock())
    }

    /// Changes the model and announces nothing, now or with a later change: for a test of what a
    /// client does when it learns of a change only by another signal.
    pub(crate) async fn change_silently<R>(&self, change: impl FnOnce(&mut M) -> R) -> R {
        let mut shown = self.shown.lock().await;
        let mut model = self.lock();
        let result = change(&mut model);
        *shown = (self.spec.render)(&model);
        result
    }

    async fn announce(&self, old: &Tree, new: &Tree) {
        if let Some(manager) = self.spec.object_manager {
            for (path, interfaces) in &old.0 {
                let after = new.0.get(path);
                let removed: Vec<&str> = interfaces
                    .keys()
                    .filter(|interface| after.is_none_or(|after| !after.contains_key(*interface)))
                    .map(String::as_str)
                    .collect();
                if !removed.is_empty() {
                    let body = (object_path(path), removed);
                    self.emit(manager, OBJECT_MANAGER, "InterfacesRemoved", &body)
                        .await;
                }
            }
            for (path, interfaces) in &new.0 {
                let before = old.0.get(path);
                let added: HashMap<&str, &Props> = interfaces
                    .iter()
                    .filter(|(interface, _)| {
                        before.is_none_or(|before| !before.contains_key(*interface))
                    })
                    .map(|(interface, props)| (interface.as_str(), props))
                    .collect();
                if !added.is_empty() {
                    let body = (object_path(path), added);
                    self.emit(manager, OBJECT_MANAGER, "InterfacesAdded", &body)
                        .await;
                }
            }
        }
        for (path, interfaces) in &new.0 {
            for (interface, props) in interfaces {
                let was = old.0.get(path).and_then(|before| before.get(interface));
                if let Some(was) = was
                    && !self.spec.quiet.contains(&interface.as_str())
                {
                    self.changed(path, interface, was, props).await;
                }
            }
        }
    }

    async fn changed(&self, path: &str, interface: &str, was: &Props, now: &Props) {
        let unannounced = |name: &str| self.spec.unannounced.contains(&name);
        let changed: HashMap<&str, &Variant<'static>> = now
            .iter()
            .filter(|(name, value)| !unannounced(name) && was.get(*name) != Some(*value))
            .map(|(name, value)| (name.as_str(), value))
            .collect();
        let invalidated: Vec<&str> = was
            .keys()
            .filter(|name| !now.contains_key(*name) && !unannounced(name))
            .map(String::as_str)
            .collect();
        if !changed.is_empty() || !invalidated.is_empty() {
            let body = (interface, changed, invalidated);
            self.emit(path, PROPERTIES, "PropertiesChanged", &body)
                .await;
        }
    }

    /// Sends a signal; a failure is logged, as a daemon would carry on.
    pub(crate) async fn emit<B>(&self, path: &str, interface: &str, member: &str, body: &B)
    where
        B: Serialize + DynamicType,
    {
        let sent = self
            .connection
            .emit_signal(None::<&str>, path, interface, member, body)
            .await;
        if let Err(error) = sent {
            warn!(daemon = self.spec.name, member, %error, "a signal wasn't sent");
        }
    }

    /// The answer to a call any daemon answers the same way, or `None` for the handler's calls.
    fn answer(&self, call: &Call) -> Option<Reply> {
        let tree = self.render();
        let manager = self.spec.object_manager == Some(call.path.as_str());
        match (call.interface.as_str(), call.member.as_str()) {
            (INTROSPECTABLE, "Introspect") => Some(match self.introspect(&tree, &call.path) {
                Some(xml) => call.ok(&xml),
                None => call.fail(UNKNOWN_OBJECT, format!("no object at {}", call.path)),
            }),
            (PEER, "Ping") => Some(call.done()),
            (OBJECT_MANAGER, "GetManagedObjects") if manager => {
                let objects: HashMap<ObjectPath<'static>, &BTreeMap<String, Props>> = tree
                    .0
                    .iter()
                    .map(|(path, interfaces)| (object_path(path), interfaces))
                    .collect();
                Some(call.ok(&objects))
            }
            _ if !tree.0.contains_key(&call.path) => {
                Some(call.fail(UNKNOWN_OBJECT, format!("no object at {}", call.path)))
            }
            (PROPERTIES, "Get") => Some(match call.args::<(String, String)>() {
                Ok((interface, name)) => match props_of(&tree, call, &interface) {
                    Ok(props) => match props.get(&name) {
                        Some(value) => call.ok(value),
                        None => call.fail(UNKNOWN_PROPERTY, format!("no property {name}")),
                    },
                    Err(reply) => reply,
                },
                Err(reply) => reply,
            }),
            (PROPERTIES, "GetAll") => Some(match call.args::<(String,)>() {
                // systemd's own clients ask with an empty interface name, for all of them
                Ok((interface,)) if interface.is_empty() => {
                    let all: Props = tree
                        .0
                        .get(&call.path)
                        .into_iter()
                        .flat_map(|interfaces| interfaces.values())
                        .flat_map(Props::clone)
                        .collect();
                    call.ok(&all)
                }
                Ok((interface,)) => match props_of(&tree, call, &interface) {
                    Ok(props) => call.ok(props),
                    Err(reply) => reply,
                },
                Err(reply) => reply,
            }),
            _ => None,
        }
    }

    /// `Introspect`'s XML for `path`: its interfaces with their methods and properties, and its
    /// children. `None` where there's nothing.
    fn introspect(&self, tree: &Tree, path: &str) -> Option<String> {
        let prefix = if path == "/" {
            "/".to_owned()
        } else {
            format!("{path}/")
        };
        let children: BTreeSet<&str> = tree
            .0
            .keys()
            .map(String::as_str)
            .chain(self.spec.object_manager)
            .filter_map(|child| child.strip_prefix(&prefix)?.split('/').next())
            .filter(|child| !child.is_empty())
            .collect();
        let interfaces = tree.0.get(path);
        let manager = self.spec.object_manager == Some(path);
        if interfaces.is_none() && children.is_empty() && !manager {
            return None;
        }
        let mut lines = vec![
            "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\""
                .to_owned(),
            " \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">".to_owned(),
            "<node>".to_owned(),
        ];
        for standard in [PROPERTIES, INTROSPECTABLE, PEER]
            .into_iter()
            .chain(manager.then_some(OBJECT_MANAGER))
        {
            lines.push(format!("  <interface name=\"{standard}\"/>"));
        }
        for (interface, props) in interfaces.into_iter().flatten() {
            lines.push(format!("  <interface name=\"{interface}\">"));
            for method in self.spec.methods {
                if method.interface == interface {
                    lines.push(format!("    <method name=\"{}\">", method.name));
                    for (direction, args) in [("in", method.input), ("out", method.output)] {
                        lines.extend(args.iter().map(|arg| {
                            format!("      <arg type=\"{arg}\" direction=\"{direction}\"/>")
                        }));
                    }
                    lines.push("    </method>".to_owned());
                }
            }
            lines.extend(props.iter().map(|(name, value)| {
                let signature = value.value_signature();
                format!("    <property name=\"{name}\" type=\"{signature}\" access=\"read\"/>")
            }));
            lines.push("  </interface>".to_owned());
        }
        lines.extend(
            children
                .into_iter()
                .map(|child| format!("  <node name=\"{child}\"/>")),
        );
        lines.push("</node>\n".to_owned());
        Some(lines.join("\n"))
    }

    async fn send(&self, reply: Reply) {
        let Reply(message, after) = reply;
        let sent = match message {
            Ok(message) => self.connection.send(&message).await,
            Err(error) => Err(error),
        };
        if let Err(error) = sent {
            warn!(daemon = self.spec.name, %error, "a reply wasn't sent");
        }
        if let Some(After(after)) = after {
            after.await;
        }
    }
}

impl<M: Send + 'static> Part for Served<M> {
    fn tape(&self) -> &Tape {
        &self.tape
    }

    fn vanish(&self) -> Boxed<'_, Result<(), String>> {
        Box::pin(async move {
            self.vanished.store(true, Ordering::SeqCst);
            let names = self
                .names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            for name in names {
                self.connection
                    .release_name(name.as_str())
                    .await
                    .map_err(|error| format!("releasing {name}: {error}"))?;
            }
            Ok(())
        })
    }

    fn back(&self) -> Boxed<'_, Result<(), String>> {
        Box::pin(async move {
            if !self.vanished.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            let names = self
                .names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            for name in names {
                own(&self.connection, &name)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })
    }

    #[cfg(test)]
    fn handled(&self) -> Vec<(String, String, String, String)> {
        let tree = self.render();
        let name = self
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .first()
            .cloned()
            .unwrap_or_default();
        let mut handled = Vec::new();
        for method in self.spec.methods {
            let path = tree
                .0
                .iter()
                .find(|(_, interfaces)| interfaces.contains_key(method.interface));
            if let Some((path, _)) = path {
                handled.push((
                    name.clone(),
                    path.clone(),
                    method.interface.to_owned(),
                    method.name.to_owned(),
                ));
            }
        }
        if let Some(path) = tree.0.keys().next() {
            for member in ["Get", "GetAll", "Set"] {
                handled.push((
                    name.clone(),
                    path.clone(),
                    PROPERTIES.to_owned(),
                    member.to_owned(),
                ));
            }
        }
        handled
    }

    fn reset(&self) -> Boxed<'_, ()> {
        Box::pin(async move {
            // taken out and put back, so that the model's lock is never held across it
            let restore = self
                .restore
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(restore) = restore {
                self.change(|model| restore(model)).await;
                *self.restore.lock().unwrap_or_else(PoisonError::into_inner) = Some(restore);
            }
        })
    }
}

fn props_of<'t>(tree: &'t Tree, call: &Call, interface: &str) -> Result<&'t Props, Reply> {
    tree.0
        .get(&call.path)
        .and_then(|interfaces| interfaces.get(interface))
        .ok_or_else(|| {
            call.fail(
                UNKNOWN_INTERFACE,
                format!("{} has no interface {interface}", call.path),
            )
        })
}

/// A method call to a daemon.
#[derive(Debug)]
pub(crate) struct Call {
    message: Message,
    pub(crate) path: String,
    pub(crate) interface: String,
    pub(crate) member: String,
}

/// The reply to a [`Call`], built.
#[derive(Debug)]
pub(crate) struct Reply(zbus::Result<Message>, Option<After>);

/// What runs once a reply is sent.
struct After(Pin<Box<dyn Future<Output = ()> + Send>>);

impl std::fmt::Debug for After {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("After")
    }
}

impl Reply {
    /// Runs `after` once the reply is sent: what a daemon announces about a change only after it
    /// answered the call that made it.
    pub(crate) fn then(mut self, after: impl Future<Output = ()> + Send + 'static) -> Self {
        self.1 = Some(After(Box::pin(after)));
        self
    }
}

impl Call {
    fn new(message: Message) -> Self {
        let header = message.header();
        let path = header.path().map(ToString::to_string).unwrap_or_default();
        let interface = header
            .interface()
            .map(ToString::to_string)
            .unwrap_or_default();
        let member = header.member().map(ToString::to_string).unwrap_or_default();
        Self {
            message,
            path,
            interface,
            member,
        }
    }

    /// The arguments, or the `InvalidArgs` reply for ones of another type.
    pub(crate) fn args<B>(&self) -> Result<B, Reply>
    where
        B: for<'d> DynamicDeserialize<'d>,
    {
        self.message
            .body()
            .deserialize()
            .map_err(|error| self.fail(INVALID_ARGS, error))
    }

    /// The arguments as JSON, one value each; none for a body that can't be read.
    pub(crate) fn args_json(&self) -> Json {
        let body = self.message.body();
        let fields = match body.deserialize::<Structure<'_>>() {
            Ok(arguments) => arguments.fields().iter().map(json).collect(),
            Err(_unreadable) => Vec::new(),
        };
        Json::Array(fields)
    }

    /// The unique name of who called.
    pub(crate) fn sender(&self) -> Option<String> {
        self.message.header().sender().map(ToString::to_string)
    }

    pub(crate) fn ok<B>(&self, body: &B) -> Reply
    where
        B: Serialize + DynamicType,
    {
        Reply(
            Message::method_return(&self.message.header()).build(body),
            None,
        )
    }

    pub(crate) fn done(&self) -> Reply {
        self.ok(&())
    }

    pub(crate) fn fail(&self, name: &str, message: impl Display) -> Reply {
        Reply(
            Message::error(&self.message.header(), name).build(&(message.to_string(),)),
            None,
        )
    }

    pub(crate) fn unknown(&self) -> Reply {
        self.fail(
            UNKNOWN_METHOD,
            format!("no method {}.{} here", self.interface, self.member),
        )
    }
}

/// A connection to the bus at `address`, and the stream its calls arrive on, set up before any
/// name is taken so that no call is lost.
pub(crate) async fn connect(address: &str) -> Result<(Connection, MessageStream), Error> {
    let connection = zbus::connection::Builder::address(address)
        .build()
        .await
        .map_err(|source| Error::Connect {
            address: address.to_owned(),
            source,
        })?;
    let calls = MessageStream::from(&connection);
    Ok((connection, calls))
}

/// Takes `name` for good: an owner already there means the fakes run twice, or a real daemon
/// reached the session's bus.
pub(crate) async fn own(connection: &Connection, name: &str) -> Result<(), Error> {
    let reply = connection
        .request_name_with_flags(name, RequestNameFlags::DO_NOT_QUEUE)
        .await
        .map_err(|source| Error::Name {
            name: name.to_owned(),
            source,
        })?;
    match reply {
        RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner => Ok(()),
        RequestNameReply::InQueue | RequestNameReply::Exists => Err(Error::NameTaken {
            name: name.to_owned(),
        }),
    }
}

/// Answers every method call that reaches `served`'s connection. The daemon's own calls run each
/// on a task of its own, so a call waiting for another peer (BlueZ asking the pairing agent)
/// holds up no other. A call is recorded first (`Introspectable` and `Peer` calls are not), then
/// the faults a test set decide what happens to it. While the daemon has vanished, every call
/// fails with `ServiceUnknown` and none is recorded.
pub(crate) fn serve<M, H, F>(served: Arc<Served<M>>, mut calls: MessageStream, handler: H)
where
    M: Send + 'static,
    H: Fn(Arc<Served<M>>, Call) -> F + Send + Sync + 'static,
    F: Future<Output = Reply> + Send + 'static,
{
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Some(message) = next(&mut calls).await {
            let message = match message {
                Ok(message) => message,
                Err(error) => {
                    debug!(daemon = served.spec.name, %error, "a message didn't read");
                    continue;
                }
            };
            if message.message_type() != Type::MethodCall {
                continue;
            }
            let call = Call::new(message);
            if served.vanished() {
                // as the bus answers a call to the peer of a daemon that went
                let gone = call.fail(SERVICE_UNKNOWN, "the daemon has left the bus");
                served.send(gone).await;
                continue;
            }
            let args = call.args_json();
            let property = match call.member.as_str() {
                "Get" | "Set" if call.interface == PROPERTIES => {
                    args.get(1).and_then(Json::as_str).map(str::to_owned)
                }
                _ => None,
            };
            if ![INTROSPECTABLE, PEER].contains(&call.interface.as_str()) {
                served.tape.record(Record::new(
                    call.sender().unwrap_or_default(),
                    call.path.clone(),
                    call.interface.clone(),
                    call.member.clone(),
                    args,
                ));
            }
            let hit = served.tape.hit(&call.member, property.as_deref());
            let served = Arc::clone(&served);
            if hit.is_none() {
                if let Some(reply) = served.answer(&call) {
                    served.send(reply).await;
                    continue;
                }
                tokio::spawn(invoke(served, Arc::clone(&handler), call));
                continue;
            }
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                if !hit.delay.is_zero() {
                    tokio::time::sleep(hit.delay).await;
                }
                match hit.fail {
                    Some((error, message)) => served.send(call.fail(&error, message)).await,
                    None => handle(served, handler, call).await,
                }
            });
        }
        debug!(daemon = served.spec.name, "the connection closed");
    });
}

/// Answers a call a standard way, or as the daemon's handler does.
async fn handle<M, H, F>(served: Arc<Served<M>>, handler: Arc<H>, call: Call)
where
    M: Send + 'static,
    H: Fn(Arc<Served<M>>, Call) -> F,
    F: Future<Output = Reply>,
{
    if let Some(reply) = served.answer(&call) {
        served.send(reply).await;
        return;
    }
    invoke(served, handler, call).await;
}

/// Answers a call as the daemon's handler does.
async fn invoke<M, H, F>(served: Arc<Served<M>>, handler: Arc<H>, call: Call)
where
    M: Send + 'static,
    H: Fn(Arc<Served<M>>, Call) -> F,
    F: Future<Output = Reply>,
{
    debug!(
        daemon = served.spec.name,
        path = %call.path,
        "{}.{}",
        call.interface,
        call.member
    );
    let reply = handler(Arc::clone(&served), call).await;
    served.send(reply).await;
}

pub(crate) async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

/// A D-Bus value as JSON: numbers, booleans and strings as themselves, paths and signatures as
/// strings, an array as an array, a dictionary as an object (a key that isn't a string as its
/// text), a structure as an array, a variant as the value in it, a file descriptor as `"fd"`.
fn json(value: &Variant<'_>) -> Json {
    match value {
        Variant::U8(number) => Json::from(*number),
        Variant::Bool(flag) => Json::from(*flag),
        Variant::I16(number) => Json::from(*number),
        Variant::U16(number) => Json::from(*number),
        Variant::I32(number) => Json::from(*number),
        Variant::U32(number) => Json::from(*number),
        Variant::I64(number) => Json::from(*number),
        Variant::U64(number) => Json::from(*number),
        Variant::F64(number) => Json::from(*number),
        Variant::Str(text) => Json::from(text.as_str()),
        Variant::Signature(signature) => Json::from(signature.to_string()),
        Variant::ObjectPath(path) => Json::from(path.as_str()),
        Variant::Variant(inner) => json(inner),
        Variant::Array(array) => Json::Array(array.inner().iter().map(json).collect()),
        Variant::Dict(dict) => Json::Object(
            dict.iter()
                .map(|(key, value)| {
                    let key = match key {
                        Variant::Str(text) => text.to_string(),
                        other => json(other).to_string(),
                    };
                    (key, json(value))
                })
                .collect(),
        ),
        Variant::Structure(structure) => Json::Array(structure.fields().iter().map(json).collect()),
        other @ Variant::Fd(_) => Json::from(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;
    use zbus::{Dict, Structure};

    use super::*;

    #[test]
    fn values_render_as_json_by_their_types() {
        assert_eq!(json(&Variant::from(7_u32)), json!(7));
        assert_eq!(json(&Variant::from(true)), json!(true));
        assert_eq!(json(&Variant::from("text")), json!("text"));
        assert_eq!(json(&Variant::from(1.5_f64)), json!(1.5));
        assert_eq!(json(&path_value("/a/b")), json!("/a/b"));
        assert_eq!(json(&Variant::from(vec![1_i32, 2])), json!([1, 2]));
        let entries: HashMap<String, Variant<'static>> =
            HashMap::from([("key".to_owned(), Variant::from("value"))]);
        assert_eq!(
            json(&Variant::from(Dict::from(entries))),
            json!({"key": "value"})
        );
        assert_eq!(
            json(&Variant::from(
                Structure::builder()
                    .add_field(1_u8)
                    .add_field("x")
                    .build()
                    .unwrap()
            )),
            json!([1, "x"])
        );
        // a variant inside a variant is the value in it
        assert_eq!(
            json(&Variant::Variant(Box::new(Variant::from(3_i64)))),
            json!(3)
        );
    }
}
