//! The property mirror: a cache of D-Bus objects' properties that a service reads instead of
//! asking the bus, and that signals keep current.
//!
//! An object is an owner (a unique name), a path and an interface. The mirror fills it with
//! `GetAll`, applies the values a `PropertiesChanged` carries as they come, and reads again only
//! the properties a signal invalidates. A signal about an object nobody tracks costs nothing. Every
//! other signal of a followed owner comes back to the service in [`Changes::signals`], for it to
//! answer (UPower's `DeviceAdded`).
//!
//! # Object managers
//!
//! [`Mirror::manage`] follows an owner's `org.freedesktop.DBus.ObjectManager` instead of explicit
//! paths: it reads `GetManagedObjects` once, after subscribing, and then follows `InterfacesAdded`
//! (whose properties count as the object's first read) and `InterfacesRemoved`, which the mirror
//! consumes: an object that appears or goes is in [`Changes::objects`], and the service never sees
//! the signals. Only the interfaces the service names are kept.
//!
//! # Filters
//!
//! [`Mirror::filter`] limits an interface to the properties a service shows. A change of any other
//! property, a value or an invalidation, is dropped before it is stored: it isn't in
//! [`Changes`] and costs no read, so the chatter of a device (BlueZ's advertisement data while
//! discovering) wakes nobody.
//!
//! # Ordering
//!
//! A `GetAll` reply and a `PropertiesChanged` can cross on the wire: the signal says a value, the
//! reply, sent earlier, says the old one. Each object therefore keeps the serial of the last
//! message applied to it, a reply or a signal, and drops a message whose serial isn't greater. A
//! sender's serials only grow, and a reply is numbered by the connection that sends the signals
//! too, so the newest value stands whichever message arrives first. A signal that arrives while the
//! object's first read is in flight waits for it, and is applied after it if it is newer.
//!
//! # Targeted reads
//!
//! A daemon that announces a change with a signal of its own instead of `PropertiesChanged`
//! (`StatusNotifierItem`'s `NewTitle`) says which properties are stale by the signal's name:
//! [`Mirror::refresh_some`] reads just those with `Properties.Get`, one task per object that reads
//! its names in turn, and applies each reply by the object's serial rule. A property whose `Get`
//! is answered with an error is missing afterwards. Names asked for while a read of the object is
//! under way wait for it and are read together, so a burst of signals costs two reads at most. An
//! object whose first read is still out is read in full again by every call.
//!
//! # Reads
//!
//! A property that holds a byte array costs about 64 bytes per byte once stored, because zvariant
//! keeps one `Value` per element: filter such properties out ([`Mirror::filter`]) and read them
//! typed. A filtered interface's replies and signals are read with the filter, so a property it
//! drops is stepped over on the wire and never becomes a value, whatever its size. An interface
//! without a filter is stored whole. An object keeps at most 64 signals while its first read is in
//! flight; older ones fold into the next.
//!
//! A mirror of apps' objects (media players, tray items) is limited with [`Mirror::cap_bodies`]:
//! an app picks what it sends, so a reply or a signal over the size is dropped, and a kept value
//! that is a container other than a string array is stepped over instead of decoded (a byte array
//! of 1 MiB would take 64). The system daemons' mirrors are not limited.
//!
//! Reads run as a task set, each under a time limit, so a hung peer stalls nothing but its own
//! object. An error reply or a timeout leaves an unread object unread (a read object keeps its
//! last values) until its next signal or [`Mirror::refresh`]; a failed listing of an object manager
//! leaves the mirror without its objects until it announces some. A broken connection ends
//! [`Mirror::poll_changed`] and [`Mirror::settle`] with an error.
//!
//! The limit is [`METHOD_TIMEOUT`], the one a connection from [`Bus::connect`] puts on every method
//! call: a peer that answers late is slow, not a broken connection ([`broken`]), whichever of the
//! two limits ends the wait first.
//!
//! # As a source
//!
//! [`Mirror::poll_changed`] is one poll that takes what is ready and applies it, and it keeps the
//! task's waker with the streams and the reads, so a change wakes the task that polls it with no
//! other event. The actor runtime follows a mirror kept in the actor's state as a
//! [`PollNext`] source.
//!
//! Nothing here starts a thread, polls, or sets a timer besides the reads' time limit.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::poll_fn;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::PollNext;
use futures_core::Stream;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::debug;
use zbus::names::{InterfaceName, MemberName, OwnedUniqueName, UniqueName};
use zbus::{
    Connection, MatchRule, Message, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant,
};

use crate::error::{no_answer, timed_out};
use crate::filtered::{
    self, Added, Capped, Changed, Filters, Interests, Limit, Listing, Properties, Shaped, Values,
};
use crate::{Bus, Error, METHOD_TIMEOUT, broken};

const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
/// A busy owner (UPower refreshing every device) signals in bursts; the signals wait here.
const SIGNAL_QUEUE: NonZeroUsize = match NonZeroUsize::new(512) {
    Some(size) => size,
    None => NonZeroUsize::MIN,
};

/// One object of the mirror: an interface of a path of an owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// The unique name of the process that serves the object.
    pub owner: OwnedUniqueName,
    /// The object's path.
    pub path: OwnedObjectPath,
    /// The interface whose properties are mirrored.
    pub interface: String,
}

impl Key {
    fn parts(&self) -> (&str, &str, &str) {
        (self.owner.as_str(), self.path.as_str(), &self.interface)
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.parts().cmp(&other.parts())
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// What [`Mirror::poll_changed`] and [`Mirror::settle`] hand back.
#[derive(Debug, Default)]
pub struct Changes {
    /// The objects whose properties changed, or were read for the first time.
    pub objects: BTreeSet<Key>,
    /// The other signals of followed owners, which the mirror doesn't know what to do with, in the
    /// order each owner sent them.
    pub signals: Vec<Message>,
}

impl Changes {
    /// Whether nothing changed and no signal came.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.signals.is_empty()
    }

    fn merge(&mut self, other: Self) {
        self.objects.extend(other.objects);
        self.signals.extend(other.signals);
    }
}

/// One interface's properties of one object.
pub struct Props {
    values: Values,
    /// Names already logged as missing or mistyped, so a daemon that never sets one logs once.
    reported: Mutex<BTreeSet<String>>,
}

impl fmt::Debug for Props {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Props")
            .field("properties", &self.values.len())
            .finish_non_exhaustive()
    }
}

impl Props {
    fn new(values: Values) -> Self {
        Self {
            values,
            reported: Mutex::new(BTreeSet::new()),
        }
    }

    /// The property `name` as a `T`. A missing property and one of another type are `None`,
    /// logged at `debug` once per name.
    pub fn get<T>(&self, name: &str) -> Option<T>
    where
        T: TryFrom<OwnedVariant>,
    {
        let Some(value) = self.values.get(name) else {
            self.report(name, "a property is missing");
            return None;
        };
        T::try_from(value.clone())
            .map_err(|_wrong_type| {
                self.report(name, "a property of an unexpected type, taken as missing");
            })
            .ok()
    }

    fn report(&self, name: &str, what: &str) {
        let first = self
            .reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned());
        if first {
            debug!(name, "{what}");
        }
    }
}

/// The most signals an object keeps while its first read is in flight.
const MAX_EARLY: usize = 64;

/// A signal that arrived before the object's first read.
#[derive(Debug)]
struct Early {
    serial: u32,
    values: Values,
}

/// What the mirror knows of one object.
#[derive(Debug, Default)]
struct Object {
    path: ObjectPath<'static>,
    /// `None` until the first read is in, and after a first read that failed.
    props: Option<Props>,
    /// The serial of the last message applied; 0 before any.
    serial: u32,
    /// Reads in flight.
    reading: usize,
    /// Signals that came while there was nothing to apply them to.
    early: Vec<Early>,
    /// Whether a targeted read of some of the properties is in flight.
    fetching: bool,
    /// The names asked for while it is, to read once it's done.
    queued: Vec<&'static str>,
}

/// What a message did to an object.
#[derive(Debug, Default, PartialEq, Eq)]
struct Applied {
    changed: bool,
    /// The object has to be read again.
    read: bool,
}

impl Object {
    /// Takes `serial` as the last message applied if it's newer than the one before. Whether it is.
    fn advance(&mut self, serial: u32) -> bool {
        let newer = serial > self.serial;
        if newer {
            self.serial = serial;
        }
        newer
    }

    fn merge(&mut self, values: Values) -> bool {
        let Some(props) = &mut self.props else {
            return false;
        };
        let mut changed = false;
        for (name, value) in values {
            if props.values.get(&name) != Some(&value) {
                props.values.insert(name, value);
                changed = true;
            }
        }
        changed
    }

    fn signal(&mut self, serial: u32, values: Values, invalidated: bool) -> Applied {
        if self.props.is_none() {
            if self.early.len() == MAX_EARLY {
                // the oldest folds into the next, which wins where both name a property
                let mut oldest = self.early.remove(0).values;
                if let Some(next) = self.early.first_mut() {
                    oldest.extend(std::mem::take(&mut next.values));
                    next.values = oldest;
                }
            }
            self.early.push(Early { serial, values });
            return Applied {
                changed: false,
                read: invalidated || self.reading == 0,
            };
        }
        if !self.advance(serial) {
            return Applied::default();
        }
        Applied {
            changed: self.merge(values),
            read: invalidated,
        }
    }

    /// Applies the answer of a targeted read: the value of the property `name`, or `None` for a
    /// property the object answered an error for, which is missing then. A reply that carries a
    /// serial and isn't newer than the last message applied is dropped; an error reply that has
    /// none is applied anyway. Whether the property changed.
    fn property(&mut self, serial: Option<u32>, name: &str, value: Option<OwnedVariant>) -> bool {
        if self.props.is_none() || serial.is_some_and(|serial| !self.advance(serial)) {
            return false;
        }
        let Some(props) = &mut self.props else {
            return false;
        };
        match value {
            Some(value) => {
                if props.values.get(name) == Some(&value) {
                    return false;
                }
                props.values.insert(name.to_owned(), value);
                true
            }
            None => props.values.remove(name).is_some(),
        }
    }

    /// The names to read next, once the one in flight is done or when none is.
    fn next_fetch(&mut self) -> Option<Vec<&'static str>> {
        self.fetching = !self.queued.is_empty();
        self.fetching.then(|| std::mem::take(&mut self.queued))
    }

    /// `None` is a read that failed.
    fn read(&mut self, serial: u32, values: Option<Values>) -> Applied {
        self.reading = self.reading.saturating_sub(1);
        let Some(values) = values else {
            if self.reading == 0 {
                self.early.clear();
            }
            return Applied::default();
        };
        if !self.advance(serial) {
            return Applied::default();
        }
        let changed = if let Some(props) = &mut self.props {
            let changed = props.values != values;
            props.values = values;
            changed
        } else {
            self.props = Some(Props::new(values));
            true
        };
        for early in std::mem::take(&mut self.early) {
            if self.advance(early.serial) {
                self.merge(early.values);
            }
        }
        Applied {
            changed,
            read: false,
        }
    }
}

/// The objects, by owner, interface and path, with no connection: what the unit tests cover.
#[derive(Debug, Default)]
struct Store {
    owners: BTreeMap<String, BTreeMap<String, BTreeMap<String, Object>>>,
    /// The serial of the last removal of an object an object manager announced, kept while that
    /// manager's listing is in flight: a listing made before the removal must not bring it back.
    removed: BTreeMap<(String, String, String), u32>,
}

impl Store {
    fn get(&self, owner: &str, path: &str, interface: &str) -> Option<&Object> {
        self.owners.get(owner)?.get(interface)?.get(path)
    }

    fn get_mut(&mut self, owner: &str, path: &str, interface: &str) -> Option<&mut Object> {
        self.owners
            .get_mut(owner)?
            .get_mut(interface)?
            .get_mut(path)
    }

    #[cfg(test)]
    fn has_owner(&self, owner: &str) -> bool {
        self.owners.contains_key(owner)
    }

    /// Whether the object is new.
    fn track(&mut self, owner: &str, path: &ObjectPath<'_>, interface: &str) -> bool {
        let objects = self
            .owners
            .entry(owner.to_owned())
            .or_default()
            .entry(interface.to_owned())
            .or_default();
        if objects.contains_key(path.as_str()) {
            return false;
        }
        objects.insert(
            path.as_str().to_owned(),
            Object {
                path: path.to_owned(),
                ..Object::default()
            },
        );
        true
    }

    /// The path and interface of every object tracked for `owner`.
    fn tracked(&self, owner: &str) -> Vec<(ObjectPath<'static>, String)> {
        self.owners
            .get(owner)
            .into_iter()
            .flatten()
            .flat_map(|(interface, objects)| {
                objects
                    .values()
                    .map(move |object| (object.path.clone(), interface.clone()))
            })
            .collect()
    }

    /// Whether the owner has no object left.
    fn untrack(&mut self, owner: &str, path: &str, interface: &str) -> bool {
        let Some(interfaces) = self.owners.get_mut(owner) else {
            return false;
        };
        if let Some(objects) = interfaces.get_mut(interface) {
            objects.remove(path);
            if objects.is_empty() {
                interfaces.remove(interface);
            }
        }
        let empty = interfaces.is_empty();
        if empty {
            self.owners.remove(owner);
        }
        empty
    }

    fn forget(&mut self, owner: &str) {
        self.owners.remove(owner);
        self.settle_removals(owner);
    }

    /// Gives the object, tracked if it wasn't, this full read of its properties at `serial`: what
    /// an object manager's listing or `InterfacesAdded` says. Nothing happens to an object that was
    /// removed after `serial`.
    fn fill(
        &mut self,
        key: (&str, &str, &str),
        path: &ObjectPath<'_>,
        serial: u32,
        values: Values,
    ) -> Applied {
        let (owner, _, interface) = key;
        if self
            .removed
            .get(&(key.0.to_owned(), key.1.to_owned(), key.2.to_owned()))
            .is_some_and(|&gone| gone >= serial)
        {
            return Applied::default();
        }
        self.track(owner, path, interface);
        self.read_started(owner, key.1, interface);
        self.read(key, serial, Some(values))
    }

    /// Drops the object an object manager removed at `serial`, remembering that when `remember`.
    /// Whether the object was there, and whether the owner has no object left.
    fn remove(&mut self, key: (&str, &str, &str), serial: u32, remember: bool) -> (bool, bool) {
        let (owner, path, interface) = key;
        if remember {
            self.removed.insert(
                (owner.to_owned(), path.to_owned(), interface.to_owned()),
                serial,
            );
        }
        let was = self.get(owner, path, interface).is_some();
        (was, self.untrack(owner, path, interface))
    }

    /// Forgets the removals of `owner`, once nothing in flight can contradict them.
    fn settle_removals(&mut self, owner: &str) {
        self.removed.retain(|(removed, _, _), _| removed != owner);
    }

    fn read_started(&mut self, owner: &str, path: &str, interface: &str) {
        if let Some(object) = self.get_mut(owner, path, interface) {
            object.reading += 1;
        }
    }

    fn signal(
        &mut self,
        key: (&str, &str, &str),
        serial: u32,
        values: Values,
        invalidated: bool,
    ) -> Applied {
        let (owner, path, interface) = key;
        self.get_mut(owner, path, interface)
            .map(|object| object.signal(serial, values, invalidated))
            .unwrap_or_default()
    }

    /// What to read of the object for a signal that makes `names` stale.
    fn fetch(&mut self, key: (&str, &str, &str), names: &[&'static str]) -> Fetch {
        let (owner, path, interface) = key;
        let Some(object) = self.get_mut(owner, path, interface) else {
            return Fetch::Nothing;
        };
        if object.props.is_none() {
            return Fetch::All;
        }
        for name in names {
            if !object.queued.contains(name) {
                object.queued.push(name);
            }
        }
        if object.fetching {
            return Fetch::Nothing;
        }
        object.next_fetch().map_or(Fetch::Nothing, Fetch::Names)
    }

    /// Applies the answers of a targeted read in order, and returns whether any property changed
    /// with the names that wait for the next read.
    fn fetched(
        &mut self,
        key: (&str, &str, &str),
        replies: Vec<Reply>,
    ) -> (bool, Option<Vec<&'static str>>) {
        let (owner, path, interface) = key;
        let Some(object) = self.get_mut(owner, path, interface) else {
            return (false, None);
        };
        let mut changed = false;
        for Reply {
            serial,
            name,
            value,
        } in replies
        {
            changed |= object.property(serial, name, value);
        }
        (changed, object.next_fetch())
    }

    fn read(&mut self, key: (&str, &str, &str), serial: u32, values: Option<Values>) -> Applied {
        let (owner, path, interface) = key;
        self.get_mut(owner, path, interface)
            .map(|object| object.read(serial, values))
            .unwrap_or_default()
    }
}

/// How a `GetAll` ended.
#[derive(Debug)]
enum Outcome {
    Read { serial: u32, values: Values },
    Failed,
    Broken(zbus::Error),
}

#[derive(Debug)]
struct ReadDone {
    key: Key,
    outcome: Outcome,
}

/// How a `GetManagedObjects` ended.
#[derive(Debug)]
enum Listed {
    Objects {
        serial: u32,
        objects: filtered::Objects,
    },
    Failed,
    Broken(zbus::Error),
}

/// What a targeted read is to do for an object.
#[derive(Debug, PartialEq, Eq)]
enum Fetch {
    Nothing,
    /// The object isn't read yet: read all of it, which includes the names.
    All,
    Names(Vec<&'static str>),
}

/// One `Properties.Get` answered.
#[derive(Debug)]
struct Reply {
    /// The reply's serial; an error the bus answered for the peer carries none.
    serial: Option<u32>,
    name: &'static str,
    /// `None` for an error reply: the property is missing.
    value: Option<OwnedVariant>,
}

/// How a targeted read ended: the replies that came, and the error that broke the connection.
#[derive(Debug)]
struct Fetched {
    key: Key,
    replies: Vec<Reply>,
    broken: Option<zbus::Error>,
}

/// What finished in the task set.
#[derive(Debug)]
enum Done {
    Read(ReadDone),
    Fetched(Fetched),
    Listed {
        owner: OwnedUniqueName,
        outcome: Listed,
    },
}

/// A `PropertiesChanged` for an object nobody knew yet, while its manager's listing was in flight.
#[derive(Debug)]
struct Unplaced {
    path: OwnedObjectPath,
    interface: String,
    serial: u32,
    values: Values,
    invalidated: Vec<String>,
}

/// An owner whose object manager the mirror follows.
#[derive(Debug)]
struct Managed {
    root: OwnedObjectPath,
    interfaces: Vec<&'static str>,
    /// Listings in flight.
    listing: usize,
    /// Signals that came before the listing could say what their object is.
    unplaced: Vec<Unplaced>,
}

impl Managed {
    fn keeps(&self, interface: &str) -> bool {
        self.interfaces.contains(&interface)
    }
}

/// A cache of D-Bus objects' properties. See the module docs.
///
/// Used from the one task that runs a service: `&mut self` everywhere it changes.
pub struct Mirror {
    /// `None` only for a mirror built for tests, which reads nothing.
    connection: Option<Connection>,
    read_timeout: Duration,
    store: Store,
    /// The subscriptions of each followed owner.
    streams: BTreeMap<String, Vec<MessageStream>>,
    /// The owners whose object managers are followed.
    managed: BTreeMap<String, Managed>,
    /// The properties kept of an interface; an interface without an entry keeps all.
    filters: Filters,
    reads: JoinSet<Done>,
}

impl fmt::Debug for Mirror {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mirror")
            .field("owners", &self.store.owners.len())
            .field(
                "objects",
                &self
                    .store
                    .owners
                    .values()
                    .flat_map(BTreeMap::values)
                    .map(BTreeMap::len)
                    .sum::<usize>(),
            )
            .field("reads", &self.reads.len())
            .finish_non_exhaustive()
    }
}

/// The mirror as the actor runtime's source: every poll is [`Mirror::poll_changed`], and it never
/// ends, as a failed connection is an error item.
impl PollNext for Mirror {
    type Item = Result<Changes, Error>;

    fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_changed(context).map(Some)
    }
}

impl Mirror {
    /// A mirror on `bus` whose reads give up after [`METHOD_TIMEOUT`]. It follows nothing yet.
    pub fn new(bus: &Bus) -> Self {
        Self::with_connection(Some(bus.connection().clone()), METHOD_TIMEOUT)
    }

    /// The same mirror with reads that give up after `limit` instead, for a test of a peer that
    /// doesn't answer.
    #[doc(hidden)]
    #[must_use]
    pub fn with_read_timeout(mut self, limit: Duration) -> Self {
        self.read_timeout = limit;
        self
    }

    fn with_connection(connection: Option<Connection>, read_timeout: Duration) -> Self {
        Self {
            connection,
            read_timeout,
            store: Store::default(),
            streams: BTreeMap::new(),
            managed: BTreeMap::new(),
            filters: Filters::default(),
            reads: JoinSet::new(),
        }
    }

    /// Keeps only `properties` of `interface`, from here on. A change of any other property, or
    /// its invalidation, is dropped: it isn't in [`Changes`] and costs no read. Set before the
    /// objects are followed; what is stored already stays.
    pub fn filter(&mut self, interface: &'static str, properties: &'static [&'static str]) {
        self.filters.keep(interface, properties);
    }

    /// Keeps only the entries `keys` of the property `property` of `interface`, from here on, when
    /// it holds a dictionary of variants (`Metadata`) or of strings: the others are stepped over
    /// on the wire. A property of another type is dropped. Set before the objects are followed;
    /// what is stored already stays.
    pub fn filter_entries(
        &mut self,
        interface: &'static str,
        property: &'static str,
        keys: &'static [&'static str],
    ) {
        self.filters.keep_entries(interface, property, keys);
    }

    /// Limits what a peer can make the mirror keep, for a mirror of apps' objects (the system
    /// daemons' are not limited): a reply or a signal whose body is over `bytes` is dropped (a
    /// reply counts as a failed read), and a kept value whose type is a container other than a
    /// string array is stepped over, as the services' properties are scalars, strings and string
    /// arrays; a dictionary property named by [`Mirror::filter_entries`] still keeps its entries.
    /// Set before the objects are followed.
    pub fn cap_bodies(&mut self, bytes: usize) {
        self.filters.limit = Some(Limit::new(bytes));
    }

    /// Follows `interface` of the object at `path` of `owner`: subscribes to the owner's signals
    /// if this is its first object, then starts a `GetAll`. Following an object again does nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Subscribe`] when the subscription fails; the object isn't followed then.
    pub async fn track(
        &mut self,
        owner: &UniqueName<'_>,
        path: &ObjectPath<'_>,
        interface: &str,
    ) -> Result<(), Error> {
        self.subscribe(owner).await?;
        if self.store.track(owner.as_str(), path, interface) {
            self.start_read(owner, path, interface);
        }
        Ok(())
    }

    /// Follows the object manager at `root` of `owner`: subscribes to the owner's signals, then
    /// starts reading `GetManagedObjects`, and keeps the objects' `interfaces`, which are in the
    /// mirror once the listing is in ([`settle`](Self::settle)). Objects that appear and go
    /// afterwards follow `InterfacesAdded` and `InterfacesRemoved`, which aren't handed back in
    /// [`Changes::signals`]; the object that came or went is in [`Changes::objects`]. An owner is
    /// followed by its manager or by explicit paths, not both: the manager's subscription covers
    /// its signals and the property changes of `interfaces` only, which is why the owner's other
    /// objects wake nobody. Following an owner's manager again replaces what it kept.
    ///
    /// # Errors
    ///
    /// [`Error::Subscribe`] when the subscription fails; the manager isn't followed then.
    pub async fn manage(
        &mut self,
        owner: &UniqueName<'_>,
        root: &ObjectPath<'_>,
        interfaces: &[&'static str],
    ) -> Result<(), Error> {
        self.subscribe_managed(owner, root, interfaces).await?;
        self.managed.insert(
            owner.as_str().to_owned(),
            Managed {
                root: root.to_owned().into(),
                interfaces: interfaces.to_vec(),
                listing: 0,
                unplaced: Vec::new(),
            },
        );
        self.start_listing(owner);
        Ok(())
    }

    /// Follows exactly the `wanted` objects of `owner`: tracks each that isn't, and untracks every
    /// tracked object of the owner that isn't in the set. Call it once per change of the set. The
    /// new objects are tracked first, so the owner's subscription isn't dropped and made again
    /// when the set is replaced.
    ///
    /// # Errors
    ///
    /// [`Error::Subscribe`] when the subscription fails; nothing is untracked then.
    pub async fn retain(
        &mut self,
        owner: &UniqueName<'_>,
        wanted: impl IntoIterator<Item = (OwnedObjectPath, &'static str)>,
    ) -> Result<(), Error> {
        let wanted: Vec<(OwnedObjectPath, &'static str)> = wanted.into_iter().collect();
        for (path, interface) in &wanted {
            self.track(owner, path, interface).await?;
        }
        for (path, interface) in self.store.tracked(owner.as_str()) {
            let kept = wanted.iter().any(|(wanted_path, wanted_interface)| {
                wanted_path.as_str() == path.as_str() && *wanted_interface == interface
            });
            if !kept {
                self.untrack(owner, &path, &interface);
            }
        }
        Ok(())
    }

    async fn subscribe(&mut self, owner: &UniqueName<'_>) -> Result<(), Error> {
        if self.streams.contains_key(owner.as_str()) {
            return Ok(());
        }
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(owner.clone())
            .build();
        self.subscribe_rules(owner, vec![rule]).await
    }

    /// Subscribes to `rules` as the owner's subscriptions, in order. Nothing on a mirror without
    /// a connection.
    async fn subscribe_rules(
        &mut self,
        owner: &UniqueName<'_>,
        rules: Vec<zbus::Result<MatchRule<'_>>>,
    ) -> Result<(), Error> {
        if self.connection.is_none() {
            return Ok(());
        }
        let mut streams = Vec::new();
        for rule in rules {
            streams.push(self.stream(rule.map_err(Error::subscribe)?).await?);
        }
        self.streams.insert(owner.as_str().to_owned(), streams);
        Ok(())
    }

    /// The subscriptions of an owner whose object manager is followed: the manager's signals
    /// first, so that an object is announced before its changes are read, then one per interface
    /// kept. The bus filters by interface, so the owner's other objects wake nobody.
    async fn subscribe_managed(
        &mut self,
        owner: &UniqueName<'_>,
        root: &ObjectPath<'_>,
        interfaces: &[&'static str],
    ) -> Result<(), Error> {
        let rules = std::iter::once(
            MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(owner.clone())
                .interface(OBJECT_MANAGER)
                .path(root.clone())
                .build(),
        )
        .chain(
            interfaces
                .iter()
                .map(|interface| properties_changed(owner, interface).build()),
        )
        .collect::<Vec<_>>();
        self.subscribe_rules(owner, rules).await
    }

    async fn stream(&self, rule: MatchRule<'_>) -> Result<MessageStream, Error> {
        let Some(connection) = &self.connection else {
            return Err(Error::Disconnected);
        };
        MessageStream::for_match_rule(rule, connection, Some(SIGNAL_QUEUE))
            .await
            .map_err(Error::subscribe)
    }

    /// Stops following the object; its owner's subscription ends with its last object, unless the
    /// owner's object manager is followed.
    pub fn untrack(&mut self, owner: &UniqueName<'_>, path: &ObjectPath<'_>, interface: &str) {
        if self.store.untrack(owner.as_str(), path.as_str(), interface)
            && !self.managed.contains_key(owner.as_str())
        {
            self.streams.remove(owner.as_str());
        }
    }

    /// Drops every object of `owner`, its object manager and its subscription: it left the bus.
    pub fn forget(&mut self, owner: &UniqueName<'_>) {
        self.store.forget(owner.as_str());
        self.managed.remove(owner.as_str());
        self.streams.remove(owner.as_str());
    }

    /// Reads the object again with `GetAll`. Nothing happens to an object that isn't followed.
    pub fn refresh(&mut self, owner: &UniqueName<'_>, path: &ObjectPath<'_>, interface: &str) {
        if self
            .store
            .get(owner.as_str(), path.as_str(), interface)
            .is_some()
        {
            self.start_read(owner, path, interface);
        }
    }

    /// Reads the properties `names` of the object with `Properties.Get`, and nothing else of it:
    /// for a daemon that says what changed with a signal of its own. An object that isn't read yet
    /// is read in full instead. Nothing happens to an object that isn't followed. A name read
    /// while a read of the object is in flight waits for it.
    pub fn refresh_some(
        &mut self,
        owner: &UniqueName<'_>,
        path: &ObjectPath<'_>,
        interface: &str,
        names: &[&'static str],
    ) {
        let key = (owner.as_str(), path.as_str(), interface);
        match self.store.fetch(key, names) {
            Fetch::Nothing => {}
            Fetch::All => self.start_read(owner, path, interface),
            Fetch::Names(names) => self.start_fetch(owner, path, interface, names),
        }
    }

    /// The properties, once the first read is in; `None` before, and after a read that failed.
    pub fn get(
        &self,
        owner: &UniqueName<'_>,
        path: &ObjectPath<'_>,
        interface: &str,
    ) -> Option<&Props> {
        self.store
            .get(owner.as_str(), path.as_str(), interface)?
            .props
            .as_ref()
    }

    /// Every object of `owner` with `interface` that has been read, by path.
    pub fn objects(
        &self,
        owner: &UniqueName<'_>,
        interface: &str,
    ) -> impl Iterator<Item = (&ObjectPath<'static>, &Props)> {
        self.store
            .owners
            .get(owner.as_str())
            .and_then(|interfaces| interfaces.get(interface))
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter_map(|object| Some((&object.path, object.props.as_ref()?)))
    }

    /// Whether no read is in flight.
    pub fn settled(&self) -> bool {
        self.reads.is_empty()
    }

    /// Waits until no read is in flight, applying what arrives meanwhile. Not for a `select!`:
    /// it takes changes out of the mirror in several steps.
    ///
    /// # Errors
    ///
    /// As [`poll_changed`](Self::poll_changed).
    pub async fn settle(&mut self) -> Result<Changes, Error> {
        let mut all = Changes::default();
        poll_fn(|context| {
            loop {
                if self.settled() {
                    return Poll::Ready(Ok(std::mem::take(&mut all)));
                }
                match self.poll_changed(context) {
                    Poll::Ready(Ok(changes)) => all.merge(changes),
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    // the last read may have failed without changing anything
                    Poll::Pending if self.settled() => {
                        return Poll::Ready(Ok(std::mem::take(&mut all)));
                    }
                    Poll::Pending => return Poll::Pending,
                }
            }
        })
        .await
    }

    /// The next changes: objects whose properties changed or were first read, and the other
    /// signals of followed owners. Every message and finished read that is there is applied
    /// before it returns, and `Pending` keeps the waker of `context` with the subscriptions and
    /// the reads, so a change wakes the task with no other event. One poll takes what is ready and
    /// applies it, so a message is never taken out of a stream or the task set without being
    /// applied.
    ///
    /// # Errors
    ///
    /// [`Error::Disconnected`] when a subscription ends, [`Error::Read`] when a read found the
    /// connection broken: the run ends.
    pub fn poll_changed(&mut self, context: &mut Context<'_>) -> Poll<Result<Changes, Error>> {
        let mut messages = Vec::new();
        let mut ended = false;
        for stream in self.streams.values_mut().flatten() {
            loop {
                match Pin::new(&mut *stream).poll_next(context) {
                    Poll::Ready(Some(Ok(message))) => messages.push(message),
                    Poll::Ready(Some(Err(error))) => {
                        debug!(
                            error = atria_core::error_chain(&error),
                            "a signal didn't read"
                        );
                    }
                    Poll::Ready(None) => {
                        ended = true;
                        break;
                    }
                    Poll::Pending => break,
                }
            }
        }
        let mut finished = Vec::new();
        while let Poll::Ready(Some(joined)) = self.reads.poll_join_next(context) {
            match joined {
                Ok(done) => finished.push(done),
                Err(error) => debug!(error = %error, "a read task ended without an answer"),
            }
        }
        if ended {
            return Poll::Ready(Err(Error::Disconnected));
        }
        let mut changes = Changes::default();
        let mut broken = None;
        let any = !messages.is_empty() || !finished.is_empty();
        for done in finished {
            if let Some(error) = self.apply_done(done, &mut changes) {
                broken = Some(error);
            }
        }
        for message in messages {
            self.apply_message(&message, &mut changes);
        }
        if let Some(error) = broken {
            return Poll::Ready(Err(Error::Read(Box::new(error))));
        }
        if !changes.is_empty() {
            return Poll::Ready(Ok(changes));
        }
        if any {
            // a read started while applying isn't in the task set's waker yet
            context.waker().wake_by_ref();
        }
        Poll::Pending
    }

    fn apply_done(&mut self, done: Done, changes: &mut Changes) -> Option<zbus::Error> {
        match done {
            Done::Read(done) => self.apply_read(done, changes),
            Done::Fetched(done) => self.apply_fetched(done, changes),
            Done::Listed { owner, outcome } => self.apply_listing(&owner, outcome, changes),
        }
    }

    fn apply_read(&mut self, done: ReadDone, changes: &mut Changes) -> Option<zbus::Error> {
        let ReadDone { key, outcome } = done;
        let (serial, values) = match outcome {
            Outcome::Read { serial, values } => (serial, Some(self.kept(&key.interface, values))),
            Outcome::Failed => (0, None),
            Outcome::Broken(error) => {
                self.store.read(key.parts(), 0, None);
                return Some(error);
            }
        };
        let applied = self.store.read(key.parts(), serial, values);
        if applied.changed {
            changes.objects.insert(key);
        }
        None
    }

    fn apply_fetched(&mut self, done: Fetched, changes: &mut Changes) -> Option<zbus::Error> {
        let Fetched {
            key,
            replies,
            broken,
        } = done;
        let (moved, next) = self.store.fetched(key.parts(), replies);
        if moved {
            changes.objects.insert(key.clone());
        }
        if broken.is_some() {
            return broken;
        }
        if let Some(names) = next {
            self.start_fetch(key.owner.inner(), &key.path, &key.interface, names);
        }
        None
    }

    fn apply_listing(
        &mut self,
        owner: &OwnedUniqueName,
        outcome: Listed,
        changes: &mut Changes,
    ) -> Option<zbus::Error> {
        let managed = self.managed.get_mut(owner.as_str())?;
        managed.listing = managed.listing.saturating_sub(1);
        let settled = managed.listing == 0;
        let unplaced = if settled {
            std::mem::take(&mut managed.unplaced)
        } else {
            Vec::new()
        };
        match outcome {
            Listed::Objects { serial, objects } => {
                for (path, interfaces) in objects {
                    for (interface, values) in interfaces {
                        self.announce(owner, &path, &interface, serial, values, changes);
                    }
                }
            }
            Listed::Failed => {}
            Listed::Broken(error) => return Some(error),
        }
        if settled {
            self.store.settle_removals(owner.as_str());
        }
        for signal in unplaced {
            self.apply_properties(owner, signal, changes);
        }
        None
    }

    /// Stores a full read of an object an object manager announced, if the owner's manager keeps
    /// the interface.
    fn announce(
        &mut self,
        owner: &OwnedUniqueName,
        path: &OwnedObjectPath,
        interface: &str,
        serial: u32,
        values: Values,
        changes: &mut Changes,
    ) {
        if !self.keeps(owner, interface) {
            return;
        }
        let values = self.kept(interface, values);
        let key = (owner.as_str(), path.as_str(), interface);
        if self.store.fill(key, path, serial, values).changed {
            changes.objects.insert(Key {
                owner: owner.clone(),
                path: path.clone(),
                interface: interface.to_owned(),
            });
        }
    }

    fn keeps(&self, owner: &OwnedUniqueName, interface: &str) -> bool {
        self.managed
            .get(owner.as_str())
            .is_some_and(|managed| managed.keeps(interface))
    }

    /// What an owner's replies and signals are read for: the interfaces its object manager names
    /// (all of them for an owner without one) and the filters.
    fn interests(&self, owner: &UniqueName<'_>) -> Interests {
        Interests {
            filters: self.filters.clone(),
            interfaces: self
                .managed
                .get(owner.as_str())
                .map(|managed| managed.interfaces.clone()),
        }
    }

    /// Takes what the interface's filter keeps of `values`.
    fn kept(&self, interface: &str, mut values: Values) -> Values {
        if let Some(properties) = self.filters.names(interface) {
            values.retain(|name, _value| properties.contains(&name.as_str()));
        }
        values
    }

    fn apply_message(&mut self, message: &Message, changes: &mut Changes) {
        let header = message.header();
        let interface = header.interface().map(InterfaceName::as_str);
        let member = header.member().map(MemberName::as_str);
        let (Some(sender), Some(path)) = (header.sender(), header.path()) else {
            changes.signals.push(message.clone());
            return;
        };
        let owner = OwnedUniqueName::from(sender.to_owned());
        let serial = message.primary_header().serial_num().get();
        match (interface, member) {
            (Some(PROPERTIES), Some("PropertiesChanged")) => {
                if let Some(limit) = &self.filters.limit
                    && !limit.admits(message, "a property change")
                {
                    return;
                }
                let body = message.body();
                let Ok(((interface, values, invalidated), _read)) =
                    body.data().deserialize_with_seed(Shaped {
                        signature: body.signature().clone(),
                        seed: Changed(&self.filters),
                    })
                else {
                    debug!("a property change of an unexpected shape");
                    return;
                };
                let signal = Unplaced {
                    path: path.clone().into(),
                    interface,
                    serial,
                    values,
                    invalidated,
                };
                self.apply_properties(&owner, signal, changes);
            }
            (Some(OBJECT_MANAGER), Some(member @ ("InterfacesAdded" | "InterfacesRemoved")))
                if self
                    .managed
                    .get(owner.as_str())
                    .is_some_and(|managed| managed.root.as_str() == path.as_str()) =>
            {
                self.apply_manager_signal(&owner, member, message, changes);
            }
            _ => changes.signals.push(message.clone()),
        }
    }

    fn apply_properties(
        &mut self,
        owner: &OwnedUniqueName,
        mut signal: Unplaced,
        changes: &mut Changes,
    ) {
        if let Some(properties) = self.filters.names(signal.interface.as_str()) {
            signal
                .values
                .retain(|name, _value| properties.contains(&name.as_str()));
            signal
                .invalidated
                .retain(|name| properties.contains(&name.as_str()));
            if signal.values.is_empty() && signal.invalidated.is_empty() {
                return;
            }
        }
        if self
            .store
            .get(owner.as_str(), signal.path.as_str(), &signal.interface)
            .is_none()
        {
            // an object its manager is still listing: its first read decides what this means
            if let Some(managed) = self.managed.get_mut(owner.as_str())
                && managed.listing > 0
                && managed.keeps(&signal.interface)
            {
                managed.unplaced.push(signal);
            }
            return;
        }
        let Unplaced {
            path,
            interface,
            serial,
            values,
            invalidated,
        } = signal;
        let applied = self.store.signal(
            (owner.as_str(), path.as_str(), interface.as_str()),
            serial,
            values,
            !invalidated.is_empty(),
        );
        if applied.read {
            self.start_read(owner.inner(), &path, &interface);
        }
        if applied.changed {
            changes.objects.insert(Key {
                owner: owner.clone(),
                path,
                interface,
            });
        }
    }

    fn apply_manager_signal(
        &mut self,
        owner: &OwnedUniqueName,
        member: &str,
        message: &Message,
        changes: &mut Changes,
    ) {
        let serial = message.primary_header().serial_num().get();
        let body = message.body();
        if member == "InterfacesAdded" {
            let interests = self.interests(owner);
            let Ok(((path, interfaces), _read)) = body.data().deserialize_with_seed(Shaped {
                signature: body.signature().clone(),
                seed: Added(&interests),
            }) else {
                debug!("an InterfacesAdded of an unexpected shape");
                return;
            };
            for (interface, values) in interfaces {
                self.announce(owner, &path, &interface, serial, values, changes);
            }
        } else {
            let Ok((path, interfaces)) = body.deserialize::<(OwnedObjectPath, Vec<String>)>()
            else {
                debug!("an InterfacesRemoved of an unexpected shape");
                return;
            };
            for interface in interfaces {
                if !self.keeps(owner, &interface) {
                    continue;
                }
                let listing = self
                    .managed
                    .get(owner.as_str())
                    .is_some_and(|managed| managed.listing > 0);
                let key = (owner.as_str(), path.as_str(), interface.as_str());
                if self.store.remove(key, serial, listing).0 {
                    changes.objects.insert(Key {
                        owner: owner.clone(),
                        path: path.clone(),
                        interface,
                    });
                }
            }
        }
    }

    fn start_read(&mut self, owner: &UniqueName<'_>, path: &ObjectPath<'_>, interface: &str) {
        self.store
            .read_started(owner.as_str(), path.as_str(), interface);
        let Some(connection) = self.connection.clone() else {
            return;
        };
        let owner = OwnedUniqueName::from(owner.to_owned());
        let path = OwnedObjectPath::from(path.to_owned());
        let interface = interface.to_owned();
        let limit = self.read_timeout;
        let filters = self.filters.clone();
        self.reads.spawn(async move {
            let body = (interface.as_str(),);
            let call = connection.call_method(
                Some(&owner),
                &path,
                Some(PROPERTIES),
                "GetAll",
                &body,
            );
            let outcome = match timeout(limit, call)
                .await
                .unwrap_or_else(|_elapsed| Err(no_answer()))
            {
                Ok(reply)
                    if filters
                        .limit
                        .as_ref()
                        .is_some_and(|limit| !limit.admits(&reply, "a read")) =>
                {
                    Outcome::Failed
                }
                Ok(reply) => match read_values(&reply, &filters, &interface) {
                    Ok(values) => Outcome::Read {
                        serial: reply.primary_header().serial_num().get(),
                        values,
                    },
                    Err(error) => {
                        debug!(error = atria_core::error_chain(&error), %interface, "a read didn't decode");
                        Outcome::Failed
                    }
                },
                Err(error) if broken(&error) => Outcome::Broken(error),
                Err(error) if timed_out(&error) => {
                    debug!(%owner, %path, %interface, "a read timed out");
                    Outcome::Failed
                }
                Err(error) => {
                    debug!(error = atria_core::error_chain(&error), %interface, "a read was refused");
                    Outcome::Failed
                }
            };
            Done::Read(ReadDone {
                key: Key {
                    owner,
                    path,
                    interface,
                },
                outcome,
            })
        });
    }

    /// Reads `names` of the object one by one with `Get`. A reply that doesn't decode, and a peer
    /// that doesn't answer in time, leave the property as it was, and the rest are not asked.
    fn start_fetch(
        &mut self,
        owner: &UniqueName<'_>,
        path: &ObjectPath<'_>,
        interface: &str,
        names: Vec<&'static str>,
    ) {
        let Some(connection) = self.connection.clone() else {
            return;
        };
        let owner = OwnedUniqueName::from(owner.to_owned());
        let path = OwnedObjectPath::from(path.to_owned());
        let interface = interface.to_owned();
        let limit = self.read_timeout;
        let caps = self.filters.limit.clone();
        self.reads.spawn(async move {
            let mut replies = Vec::new();
            let mut broken_by = None;
            for name in names {
                let body = (interface.as_str(), name);
                let call =
                    connection.call_method(Some(&owner), &path, Some(PROPERTIES), "Get", &body);
                match timeout(limit, call)
                    .await
                    .unwrap_or_else(|_elapsed| Err(no_answer()))
                {
                    Ok(reply)
                        if caps
                            .as_ref()
                            .is_some_and(|caps| !caps.admits(&reply, "a property")) => {}
                    Ok(reply) => match read_value(&reply, caps.is_some()) {
                        Ok(Some(value)) => replies.push(Reply {
                            serial: Some(reply.primary_header().serial_num().get()),
                            name,
                            value: Some(value),
                        }),
                        Ok(None) => {
                            debug!(%interface, name, "a property of a type the mirror doesn't keep");
                        }
                        Err(error) => {
                            debug!(error = atria_core::error_chain(&error), %interface, name, "a property didn't decode");
                        }
                    },
                    Err(error) if broken(&error) => {
                        broken_by = Some(error);
                        break;
                    }
                    Err(error) if timed_out(&error) => {
                        debug!(%owner, %path, %interface, name, "a property read timed out");
                        break;
                    }
                    Err(zbus::Error::MethodError(_, _, reply)) => replies.push(Reply {
                        serial: Some(reply.primary_header().serial_num().get()),
                        name,
                        value: None,
                    }),
                    Err(zbus::Error::FDO(_)) => replies.push(Reply {
                        serial: None,
                        name,
                        value: None,
                    }),
                    Err(error) => {
                        debug!(error = atria_core::error_chain(&error), %interface, name, "a property was refused");
                    }
                }
            }
            Done::Fetched(Fetched {
                key: Key {
                    owner,
                    path,
                    interface,
                },
                replies,
                broken: broken_by,
            })
        });
    }

    /// Reads the owner's `GetManagedObjects`.
    fn start_listing(&mut self, owner: &UniqueName<'_>) {
        let Some(connection) = self.connection.clone() else {
            return;
        };
        let Some(managed) = self.managed.get_mut(owner.as_str()) else {
            return;
        };
        managed.listing += 1;
        let root = managed.root.clone();
        let owner = OwnedUniqueName::from(owner.to_owned());
        let limit = self.read_timeout;
        let interests = self.interests(&owner);
        self.reads.spawn(async move {
            let call = connection.call_method(
                Some(&owner),
                &root,
                Some(OBJECT_MANAGER),
                "GetManagedObjects",
                &(),
            );
            let outcome = match timeout(limit, call)
                .await
                .unwrap_or_else(|_elapsed| Err(no_answer()))
            {
                Ok(reply) => match read_listing(&reply, &interests) {
                    Ok(objects) => Listed::Objects {
                        serial: reply.primary_header().serial_num().get(),
                        objects,
                    },
                    Err(error) => {
                        debug!(error = atria_core::error_chain(&error), %owner, "a listing didn't decode");
                        Listed::Failed
                    }
                },
                Err(error) if broken(&error) => Listed::Broken(error),
                Err(error) if timed_out(&error) => {
                    debug!(%owner, %root, "a listing timed out");
                    Listed::Failed
                }
                Err(error) => {
                    debug!(error = atria_core::error_chain(&error), %owner, "a listing was refused");
                    Listed::Failed
                }
            };
            Done::Listed { owner, outcome }
        });
    }
}

/// The values of a `GetAll` reply of `interface` that its filter keeps.
fn read_values(reply: &Message, filters: &Filters, interface: &str) -> zbus::Result<Values> {
    let body = reply.body();
    let (values, _read) = body.data().deserialize_with_seed(Shaped {
        signature: body.signature().clone(),
        seed: Properties { filters, interface },
    })?;
    Ok(values)
}

/// The value of a `Get` reply; with `capped`, `None` for a type that amplifies.
fn read_value(reply: &Message, capped: bool) -> zbus::Result<Option<OwnedVariant>> {
    let body = reply.body();
    if !capped {
        return body.deserialize::<OwnedVariant>().map(Some);
    }
    let (value, _read) = body.data().deserialize_with_seed(Shaped {
        signature: body.signature().clone(),
        seed: Capped,
    })?;
    Ok(value)
}

/// The objects of a `GetManagedObjects` reply, with what `interests` keeps of them.
fn read_listing(reply: &Message, interests: &Interests) -> zbus::Result<filtered::Objects> {
    let body = reply.body();
    let (objects, _read) = body.data().deserialize_with_seed(Shaped {
        signature: body.signature().clone(),
        seed: Listing(interests),
    })?;
    Ok(objects)
}

/// The rule for the `PropertiesChanged` signals of `owner` about `interface`.
fn properties_changed<'a>(
    owner: &UniqueName<'a>,
    interface: &'a str,
) -> zbus::match_rule::Builder<'a> {
    MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(owner.clone())
        .interface(PROPERTIES)
        .member("PropertiesChanged")
        .arg(0, interface)
}

impl Mirror {
    /// A mirror with no connection: it reads nothing, and [`fill`](Self::fill) puts objects
    /// in. Only for tests of what reads a mirror.
    #[doc(hidden)]
    pub fn detached() -> Self {
        Self::with_connection(None, Duration::ZERO)
    }

    /// Follows the object and gives it these properties, as a first read would. Only for a
    /// [`detached`](Self::detached) mirror, and only for tests.
    #[doc(hidden)]
    pub fn fill<'a>(
        &mut self,
        owner: &UniqueName<'_>,
        path: &ObjectPath<'_>,
        interface: &str,
        properties: impl IntoIterator<Item = (&'a str, zbus::Variant<'static>)>,
    ) {
        self.store.track(owner.as_str(), path, interface);
        self.store.read(
            (owner.as_str(), path.as_str(), interface),
            1,
            Some(values_of(properties)),
        );
    }
}

impl Props {
    /// Properties of no object. Only for tests of what reads them.
    #[doc(hidden)]
    pub fn from_entries<'a>(
        entries: impl IntoIterator<Item = (&'a str, zbus::Variant<'static>)>,
    ) -> Self {
        Self::new(values_of(entries))
    }
}

fn values_of<'a>(entries: impl IntoIterator<Item = (&'a str, zbus::Variant<'static>)>) -> Values {
    entries
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_owned(), OwnedVariant::try_from(value).ok()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const OWNER: &str = ":1.5";
    const PATH: &str = "/org/example/Thing";
    const INTERFACE: &str = "org.example.Thing";
    const KEY: (&str, &str, &str) = (OWNER, PATH, INTERFACE);

    fn values<const N: usize>(entries: [(&str, u32); N]) -> Values {
        entries
            .into_iter()
            .map(|(name, value)| (name.to_owned(), OwnedVariant::from(value)))
            .collect()
    }

    fn tracked() -> Store {
        let mut store = Store::default();
        assert!(store.track(
            OWNER,
            &ObjectPath::from_static_str_unchecked(PATH),
            INTERFACE
        ));
        store.read_started(OWNER, PATH, INTERFACE);
        store
    }

    fn read_value(store: &Store, name: &str) -> Option<u32> {
        store
            .get(OWNER, PATH, INTERFACE)?
            .props
            .as_ref()?
            .get::<u32>(name)
    }

    #[test]
    fn the_tracked_objects_of_an_owner_are_listed_by_path_and_interface() {
        let mut store = tracked();
        let other = ObjectPath::from_static_str_unchecked("/org/example/Other");
        store.track(OWNER, &other, INTERFACE);
        store.track(OWNER, &other, "org.example.More");
        store.track(":1.6", &other, INTERFACE);
        let mut listed: Vec<_> = store
            .tracked(OWNER)
            .into_iter()
            .map(|(path, interface)| (path.as_str().to_owned(), interface))
            .collect();
        listed.sort();
        assert_eq!(
            listed,
            [
                (other.as_str().to_owned(), "org.example.More".to_owned()),
                (other.as_str().to_owned(), INTERFACE.to_owned()),
                (PATH.to_owned(), INTERFACE.to_owned()),
            ]
        );
        assert_eq!(store.tracked(":1.7").len(), 0);
        store.untrack(OWNER, other.as_str(), "org.example.More");
        assert_eq!(store.tracked(OWNER).len(), 2);
    }

    #[test]
    fn an_object_shows_only_once_its_first_read_is_in() {
        let mut store = tracked();
        assert_eq!(read_value(&store, "A"), None);
        assert!(store.get(OWNER, PATH, INTERFACE).unwrap().props.is_none());
        let applied = store.read(KEY, 10, Some(values([("A", 1)])));
        assert_eq!(
            applied,
            Applied {
                changed: true,
                read: false
            }
        );
        assert_eq!(read_value(&store, "A"), Some(1));
    }

    #[test]
    fn a_signal_is_applied_by_value_without_a_read() {
        let mut store = tracked();
        store.read(KEY, 10, Some(values([("A", 1), ("B", 2)])));
        let applied = store.signal(KEY, 11, values([("A", 5)]), false);
        assert_eq!(
            applied,
            Applied {
                changed: true,
                read: false
            }
        );
        assert_eq!(read_value(&store, "A"), Some(5));
        assert_eq!(read_value(&store, "B"), Some(2));
        let same = store.signal(KEY, 12, values([("A", 5)]), false);
        assert_eq!(same, Applied::default());
    }

    #[test]
    fn a_signal_older_than_the_reply_is_dropped() {
        let mut store = tracked();
        store.read(KEY, 20, Some(values([("A", 2)])));
        // sent before the reply was made, and arriving after it
        let applied = store.signal(KEY, 19, values([("A", 1)]), false);
        assert_eq!(applied, Applied::default());
        assert_eq!(read_value(&store, "A"), Some(2));
    }

    #[test]
    fn a_signal_newer_than_the_reply_that_came_first_stands() {
        let mut store = tracked();
        store.read(KEY, 20, Some(values([("A", 1)])));
        store.signal(KEY, 21, values([("A", 2)]), false);
        assert_eq!(read_value(&store, "A"), Some(2));
    }

    #[test]
    fn a_signal_before_the_first_read_waits_for_it_and_wins_if_newer() {
        let mut store = tracked();
        // newer than the reply: applied after it
        let early = store.signal(KEY, 31, values([("A", 3)]), false);
        assert_eq!(early, Applied::default());
        // older than the reply: the reply already shows it
        store.signal(KEY, 29, values([("B", 9)]), false);
        let applied = store.read(KEY, 30, Some(values([("A", 1), ("B", 2)])));
        assert!(applied.changed);
        assert_eq!(read_value(&store, "A"), Some(3));
        assert_eq!(read_value(&store, "B"), Some(2));
    }

    #[test]
    fn the_signals_before_the_first_read_are_bounded_and_the_newest_still_wins() {
        let mut store = tracked();
        for serial in 100..100 + 10 * u32::try_from(MAX_EARLY).unwrap() {
            store.signal(KEY, serial, values([("A", serial)]), false);
        }
        store.signal(KEY, 5, values([("B", 7)]), false);
        let object = store.get_mut(OWNER, PATH, INTERFACE).unwrap();
        assert!(object.early.len() <= MAX_EARLY);
        store.read(KEY, 50, Some(values([("A", 1), ("B", 2)])));
        assert_eq!(read_value(&store, "A"), Some(100 + 10 * 64 - 1));
    }

    #[test]
    fn an_equal_serial_is_dropped() {
        let mut store = tracked();
        store.read(KEY, 10, Some(values([("A", 1)])));
        assert_eq!(
            store.signal(KEY, 10, values([("A", 2)]), false),
            Applied::default()
        );
        assert_eq!(read_value(&store, "A"), Some(1));
    }

    #[test]
    fn an_invalidated_property_asks_for_a_read() {
        let mut store = tracked();
        store.read(KEY, 10, Some(values([("A", 1)])));
        let applied = store.signal(KEY, 11, values([]), true);
        assert_eq!(
            applied,
            Applied {
                changed: false,
                read: true
            }
        );
        assert_eq!(read_value(&store, "A"), Some(1));
    }

    #[test]
    fn a_signal_for_an_unread_object_with_no_read_in_flight_starts_one() {
        let mut store = tracked();
        store.read(KEY, 0, None);
        let applied = store.signal(KEY, 5, values([("A", 1)]), false);
        assert!(applied.read);
        assert_eq!(read_value(&store, "A"), None);
    }

    #[test]
    fn a_failed_read_leaves_the_object_unread_and_a_read_one_as_it_was() {
        let mut store = tracked();
        assert_eq!(store.read(KEY, 0, None), Applied::default());
        assert_eq!(read_value(&store, "A"), None);
        store.read_started(OWNER, PATH, INTERFACE);
        store.read(KEY, 10, Some(values([("A", 1)])));
        store.read_started(OWNER, PATH, INTERFACE);
        store.read(KEY, 0, None);
        assert_eq!(read_value(&store, "A"), Some(1));
    }

    #[test]
    fn a_signal_for_an_object_nobody_tracks_is_dropped() {
        let mut store = tracked();
        let applied = store.signal((OWNER, "/other", INTERFACE), 5, values([("A", 1)]), true);
        assert_eq!(applied, Applied::default());
    }

    #[test]
    fn untracking_the_last_object_of_an_owner_says_so() {
        let mut store = tracked();
        store.track(
            OWNER,
            &ObjectPath::from_static_str_unchecked("/org/example/Other"),
            INTERFACE,
        );
        assert!(!store.untrack(OWNER, PATH, INTERFACE));
        assert!(store.get(OWNER, PATH, INTERFACE).is_none());
        assert!(store.untrack(OWNER, "/org/example/Other", INTERFACE));
        assert!(!store.has_owner(OWNER));
    }

    #[test]
    fn forgetting_an_owner_drops_all_its_objects() {
        let mut store = tracked();
        store.forget(OWNER);
        assert!(store.get(OWNER, PATH, INTERFACE).is_none());
        let applied = store.signal(KEY, 5, values([("A", 1)]), true);
        assert_eq!(applied, Applied::default());
    }

    fn path(text: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(text).unwrap()
    }

    fn owner() -> OwnedUniqueName {
        OwnedUniqueName::try_from(OWNER).unwrap()
    }

    fn signal(serial: u32, values: Values, invalidated: &[&str]) -> Unplaced {
        Unplaced {
            path: path(PATH),
            interface: INTERFACE.to_owned(),
            serial,
            values,
            invalidated: invalidated.iter().map(ToString::to_string).collect(),
        }
    }

    fn object_read(mirror: &Mirror, name: &str) -> Option<u32> {
        mirror
            .get(
                &owner(),
                &ObjectPath::from_static_str_unchecked(PATH),
                INTERFACE,
            )?
            .get::<u32>(name)
    }

    fn reading(mirror: &Mirror) -> usize {
        mirror.store.get(OWNER, PATH, INTERFACE).unwrap().reading
    }

    fn filled() -> Mirror {
        let mut mirror = Mirror::detached();
        mirror.filter(INTERFACE, &["A"]);
        mirror.fill(
            &owner(),
            &ObjectPath::from_static_str_unchecked(PATH),
            INTERFACE,
            [("A", zbus::Variant::from(1_u32))],
        );
        mirror
    }

    #[test]
    fn an_announced_object_is_tracked_and_read_by_its_properties() {
        let mut store = Store::default();
        let applied = store.fill(
            KEY,
            &ObjectPath::from_static_str_unchecked(PATH),
            10,
            values([("A", 1)]),
        );
        assert!(applied.changed);
        assert_eq!(read_value(&store, "A"), Some(1));
        let again = store.fill(
            KEY,
            &ObjectPath::from_static_str_unchecked(PATH),
            9,
            values([("A", 2)]),
        );
        assert_eq!(
            again,
            Applied::default(),
            "an older announcement is dropped"
        );
        assert_eq!(read_value(&store, "A"), Some(1));
    }

    #[test]
    fn a_listing_made_before_a_removal_doesnt_bring_the_object_back() {
        let mut store = Store::default();
        let at = ObjectPath::from_static_str_unchecked(PATH);
        store.fill(KEY, &at, 10, values([("A", 1)]));
        assert_eq!(store.remove(KEY, 20, true), (true, true));
        assert!(store.get(OWNER, PATH, INTERFACE).is_none());
        // the listing was made at 15 and arrives after the removal
        assert_eq!(
            store.fill(KEY, &at, 15, values([("A", 1)])),
            Applied::default()
        );
        assert!(store.get(OWNER, PATH, INTERFACE).is_none());
        // an announcement after the removal stands
        assert!(store.fill(KEY, &at, 21, values([("A", 3)])).changed);
        assert_eq!(read_value(&store, "A"), Some(3));
        // and once the listing is in, nothing is remembered
        store.remove(KEY, 30, true);
        store.settle_removals(OWNER);
        assert!(store.fill(KEY, &at, 25, values([("A", 4)])).changed);
    }

    #[test]
    fn a_removal_nobody_waits_for_isnt_remembered() {
        let mut store = Store::default();
        let at = ObjectPath::from_static_str_unchecked(PATH);
        store.fill(KEY, &at, 10, values([("A", 1)]));
        assert_eq!(store.remove(KEY, 20, false), (true, true));
        assert_eq!(store.remove(KEY, 21, false), (false, false));
        assert!(store.fill(KEY, &at, 15, values([("A", 1)])).changed);
    }

    #[test]
    fn a_filtered_change_is_dropped_and_a_kept_one_is_applied_without_the_rest() {
        let mut mirror = filled();
        let mut changes = Changes::default();
        mirror.apply_properties(&owner(), signal(5, values([("B", 7)]), &[]), &mut changes);
        assert!(changes.is_empty());
        assert_eq!(object_read(&mirror, "B"), None);

        mirror.apply_properties(
            &owner(),
            signal(6, values([("A", 2), ("B", 7)]), &[]),
            &mut changes,
        );
        assert_eq!(changes.objects.len(), 1);
        assert_eq!(object_read(&mirror, "A"), Some(2));
        assert_eq!(
            object_read(&mirror, "B"),
            None,
            "a property that isn't kept isn't stored"
        );
    }

    #[test]
    fn the_invalidation_of_a_filtered_property_costs_no_read() {
        let mut mirror = filled();
        let mut changes = Changes::default();
        mirror.apply_properties(&owner(), signal(5, values([]), &["B"]), &mut changes);
        assert!(changes.is_empty());
        assert_eq!(reading(&mirror), 0);
        mirror.apply_properties(&owner(), signal(6, values([]), &["B", "A"]), &mut changes);
        assert_eq!(
            reading(&mirror),
            1,
            "a kept property's invalidation reads again"
        );
    }

    #[test]
    fn a_listing_and_the_signals_that_crossed_it_agree() {
        let mut mirror = Mirror::detached();
        mirror.managed.insert(
            OWNER.to_owned(),
            Managed {
                root: path("/"),
                interfaces: vec![INTERFACE],
                listing: 1,
                unplaced: Vec::new(),
            },
        );
        let mut changes = Changes::default();
        // two signals of an object the listing hasn't named yet: the newer one is after the listing
        mirror.apply_properties(&owner(), signal(4, values([("A", 4)]), &[]), &mut changes);
        mirror.apply_properties(&owner(), signal(6, values([("A", 6)]), &[]), &mut changes);
        assert!(changes.is_empty());

        let objects = filtered::Objects::from([(
            path(PATH),
            HashMap::from([(INTERFACE.to_owned(), values([("A", 5), ("B", 5)]))]),
        )]);
        let broken = mirror.apply_listing(
            &owner(),
            Listed::Objects { serial: 5, objects },
            &mut changes,
        );
        assert!(broken.is_none());
        assert_eq!(changes.objects.len(), 1);
        assert_eq!(object_read(&mirror, "A"), Some(6));
        assert_eq!(object_read(&mirror, "B"), Some(5));
    }

    #[test]
    fn only_the_interfaces_a_manager_keeps_are_filled() {
        let mut mirror = Mirror::detached();
        mirror.managed.insert(
            OWNER.to_owned(),
            Managed {
                root: path("/"),
                interfaces: vec![INTERFACE],
                listing: 0,
                unplaced: Vec::new(),
            },
        );
        let mut changes = Changes::default();
        mirror.announce(
            &owner(),
            &path(PATH),
            "org.example.Other",
            5,
            values([("A", 1)]),
            &mut changes,
        );
        assert!(changes.is_empty());
        mirror.announce(
            &owner(),
            &path(PATH),
            INTERFACE,
            5,
            values([("A", 1)]),
            &mut changes,
        );
        assert_eq!(changes.objects.len(), 1);
    }

    #[test]
    fn a_missing_and_a_mistyped_property_are_none() {
        let props = Props::new(values([("A", 1)]));
        assert_eq!(props.get::<u32>("A"), Some(1));
        assert_eq!(props.get::<String>("A"), None);
        assert_eq!(props.get::<u32>("Z"), None);
    }

    fn reply(serial: Option<u32>, name: &'static str, value: Option<u32>) -> Reply {
        Reply {
            serial,
            name,
            value: value.map(OwnedVariant::from),
        }
    }

    fn read_object() -> Store {
        let mut store = tracked();
        store.read(KEY, 10, Some(values([("A", 1), ("B", 2)])));
        store
    }

    #[test]
    fn a_targeted_read_changes_only_the_names_it_read() {
        let mut store = read_object();
        let names = ["A"];
        assert_eq!(store.fetch(KEY, &names), Fetch::Names(vec!["A"]));
        let (changed, next) = store.fetched(KEY, vec![reply(Some(11), "A", Some(5))]);
        assert!(changed);
        assert_eq!(next, None);
        assert_eq!(read_value(&store, "A"), Some(5));
        assert_eq!(read_value(&store, "B"), Some(2));
    }

    #[test]
    fn an_error_reply_leaves_the_property_missing_and_the_others_apply() {
        let mut store = read_object();
        store.fetch(KEY, &["A", "B"]);
        let (changed, _) = store.fetched(
            KEY,
            vec![reply(Some(11), "A", Some(7)), reply(Some(12), "B", None)],
        );
        assert!(changed);
        assert_eq!(read_value(&store, "A"), Some(7));
        assert_eq!(read_value(&store, "B"), None);
        // an error the bus answered has no serial and applies all the same
        store.fetch(KEY, &["A"]);
        store.fetched(KEY, vec![reply(None, "A", None)]);
        assert_eq!(read_value(&store, "A"), None);
    }

    #[test]
    fn a_reply_older_than_what_was_applied_is_dropped() {
        let mut store = read_object();
        store.signal(KEY, 20, values([("B", 9)]), false);
        store.fetch(KEY, &["A"]);
        let (changed, _) = store.fetched(KEY, vec![reply(Some(15), "A", Some(5))]);
        assert!(!changed);
        assert_eq!(read_value(&store, "A"), Some(1));
        // a newer one applies, and a reply that says what is known changes nothing
        store.fetch(KEY, &["A"]);
        assert!(store.fetched(KEY, vec![reply(Some(21), "A", Some(5))]).0);
        store.fetch(KEY, &["A"]);
        assert!(!store.fetched(KEY, vec![reply(Some(22), "A", Some(5))]).0);
    }

    #[test]
    fn names_asked_for_during_a_read_wait_for_it_and_are_read_once() {
        let mut store = read_object();
        assert_eq!(store.fetch(KEY, &["A"]), Fetch::Names(vec!["A"]));
        assert_eq!(store.fetch(KEY, &["B", "A"]), Fetch::Nothing);
        assert_eq!(store.fetch(KEY, &["B"]), Fetch::Nothing);
        let (_, next) = store.fetched(KEY, vec![reply(Some(11), "A", Some(5))]);
        assert_eq!(next, Some(vec!["B", "A"]));
        let (_, next) = store.fetched(KEY, Vec::new());
        assert_eq!(next, None);
        assert_eq!(store.fetch(KEY, &["A"]), Fetch::Names(vec!["A"]));
    }

    #[test]
    fn an_object_not_read_yet_is_read_in_full_and_one_not_followed_not_at_all() {
        let mut store = tracked();
        assert_eq!(store.fetch(KEY, &["A"]), Fetch::All);
        assert_eq!(
            store.fetch((OWNER, "/org/example/Other", INTERFACE), &["A"]),
            Fetch::Nothing
        );
    }
}
