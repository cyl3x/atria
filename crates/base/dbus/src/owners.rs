use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::pin::Pin;
use std::task::{Context, Poll};

use atria_core::actor::{PollNext, RetryWhen};
use futures_core::Stream;
use tracing::debug;
use zbus::fdo::DBusProxy;
use zbus::names::{BusName, OwnedBusName, OwnedUniqueName};
use zbus::proxy::CacheProperties;
use zbus::{MatchRule, Message, MessageStream};

use crate::{Bus, Error, absent};

const DBUS: &str = "org.freedesktop.DBus";

/// A bus name, or a namespace of names, a service follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Name {
    /// This name only.
    Exact(&'static str),
    /// This name and every name below it: `org.example` covers `org.example` and `org.example.A`,
    /// not `org.examples`.
    Namespace(&'static str),
}

impl Name {
    fn matches(self, name: &str) -> bool {
        match self {
            Self::Exact(exact) => name == exact,
            Self::Namespace(namespace) => {
                name == namespace
                    || name
                        .strip_prefix(namespace)
                        .is_some_and(|rest| rest.starts_with('.'))
            }
        }
    }
}

/// One `NameOwnerChanged`, in the bus's order.
#[derive(Debug)]
struct Change {
    serial: NonZeroU32,
    name: String,
    owner: Option<OwnedUniqueName>,
}

/// Applies `changes` in order, the last one of a name winning, and returns the names whose owner
/// differs afterwards.
fn apply(owners: &mut BTreeMap<String, OwnedUniqueName>, changes: Vec<Change>) -> BTreeSet<String> {
    let mut before = BTreeMap::new();
    for change in &changes {
        before
            .entry(change.name.clone())
            .or_insert_with(|| owners.get(&change.name).cloned());
    }
    for change in changes {
        match change.owner {
            Some(owner) => owners.insert(change.name, owner),
            None => owners.remove(&change.name),
        };
    }
    before
        .into_iter()
        .filter(|(name, old)| owners.get(name) != old.as_ref())
        .map(|(name, _old)| name)
        .collect()
}

/// Who owns the names a service follows: a snapshot of the owners that
/// [`poll_changed`](Self::poll_changed) keeps current.
///
/// The names come from the service's code ([`follow`](Self::follow)) or arrive at runtime, such as
/// the unique name a tray item registers ([`follow_name`](Self::follow_name)).
#[derive(Debug)]
pub struct Owners {
    bus: Bus,
    names: Vec<Name>,
    streams: Vec<MessageStream>,
    /// The names followed one by one, each with its own subscription.
    runtime: BTreeMap<String, MessageStream>,
    current: BTreeMap<String, OwnedUniqueName>,
}

impl Owners {
    /// Subscribes to the bus's `NameOwnerChanged` for `names`, then reads who owns them now: a
    /// change in between isn't lost.
    ///
    /// # Errors
    ///
    /// [`Error::Subscribe`] when a subscription or a read fails.
    pub async fn follow(bus: &Bus, names: &[Name]) -> Result<Self, Error> {
        let mut streams = Vec::with_capacity(names.len());
        for name in names {
            let rule = name_changes();
            let rule = match name {
                Name::Exact(exact) => rule.arg(0, *exact),
                Name::Namespace(namespace) => rule.arg0ns(*namespace),
            }
            .build()
            .map_err(Error::subscribe)?;
            streams.push(
                MessageStream::for_match_rule(rule, bus.connection(), None)
                    .await
                    .map_err(Error::subscribe)?,
            );
        }
        let current = read(bus, names).await.map_err(Error::subscribe)?;
        Ok(Self {
            bus: bus.clone(),
            names: names.to_vec(),
            streams,
            runtime: BTreeMap::new(),
            current,
        })
    }

    /// Follows one more name, as [`follow`](Self::follow) follows its own: subscribes, then reads
    /// who owns it, so a change in between isn't lost. The name may be a unique name, whose
    /// owner is itself while its connection lasts. Following a name again does nothing. A name
    /// nobody owns has no [`owner`](Self::owner), and an owner that appears later is a change.
    ///
    /// # Errors
    ///
    /// [`Error::Subscribe`] when the subscription or the read fails; the name isn't followed then.
    pub async fn follow_name(&mut self, name: OwnedBusName) -> Result<(), Error> {
        if self.runtime.contains_key(name.as_str()) {
            return Ok(());
        }
        let rule = name_changes()
            .arg(0, name.as_str())
            .build()
            .map_err(Error::subscribe)?;
        let stream = MessageStream::for_match_rule(rule, self.bus.connection(), None)
            .await
            .map_err(Error::subscribe)?;
        let owner = owner_of(self.bus.connection(), name.as_str())
            .await
            .map_err(Error::subscribe)?;
        if let Some(owner) = owner {
            self.current.insert(name.to_string(), owner);
        }
        self.runtime.insert(name.to_string(), stream);
        Ok(())
    }

    /// Stops following a name [`follow_name`](Self::follow_name) followed. A name the service's
    /// code follows stays followed, and a name that isn't followed is ignored.
    pub fn unfollow_name(&mut self, name: &BusName<'_>) {
        if self.runtime.remove(name.as_str()).is_some()
            && !self.names.iter().any(|followed| followed.matches(name))
        {
            self.current.remove(name.as_str());
        }
    }

    /// The unique name that owns `name`, if anyone does.
    pub fn owner(&self, name: &str) -> Option<&OwnedUniqueName> {
        self.current.get(name)
    }

    /// Every followed name that has an owner, with it, sorted by name.
    pub fn owners(&self) -> impl Iterator<Item = (&str, &OwnedUniqueName)> {
        self.current
            .iter()
            .map(|(name, owner)| (name.as_str(), owner))
    }

    /// The names whose owner differs, once some does. Changes that are queued together come at
    /// once, applied in the bus's order. `Pending` keeps the waker of `context` with every
    /// subscription, so a change wakes the task with no other event. Every change it reads is
    /// applied before it returns, except by a poll that returns an error.
    ///
    /// # Errors
    ///
    /// [`Error::Disconnected`] when a subscription ends: the connection is gone.
    pub fn poll_changed(
        &mut self,
        context: &mut Context<'_>,
    ) -> Poll<Result<BTreeSet<String>, Error>> {
        let mut batch = Vec::new();
        let mut ended = false;
        // every stream is polled until it is pending, which keeps the waker with each of them
        for stream in self.streams.iter_mut().chain(self.runtime.values_mut()) {
            while let Poll::Ready(item) = Pin::new(&mut *stream).poll_next(context) {
                let Some(item) = item else {
                    ended = true;
                    break;
                };
                batch.push(item);
            }
        }
        if ended {
            return Poll::Ready(Err(Error::Disconnected));
        }
        let mut changes: Vec<Change> = batch
            .into_iter()
            .filter_map(|item| self.parse(item))
            .collect();
        // two subscriptions can both match one change; the bus numbers them in the order it
        // sent them
        changes.sort_by_key(|change| change.serial);
        let moved = apply(&mut self.current, changes);
        if moved.is_empty() {
            Poll::Pending
        } else {
            Poll::Ready(Ok(moved))
        }
    }

    fn followed(&self, name: &str) -> bool {
        self.runtime.contains_key(name) || self.names.iter().any(|followed| followed.matches(name))
    }

    fn parse(&self, item: zbus::Result<Message>) -> Option<Change> {
        let message = match item {
            Ok(message) => message,
            Err(error) => {
                debug!(
                    error = atria_core::error_chain(&error),
                    "a name change didn't read"
                );
                return None;
            }
        };
        let Ok((name, _old, new)) = message.body().deserialize::<(String, String, String)>() else {
            debug!("a name change of an unexpected shape");
            return None;
        };
        if !self.followed(&name) {
            return None;
        }
        let owner = if new.is_empty() {
            None
        } else {
            match OwnedUniqueName::try_from(new) {
                Ok(owner) => Some(owner),
                Err(_invalid) => {
                    debug!(name, "a name change to an invalid owner");
                    return None;
                }
            }
        };
        Some(Change {
            serial: message.primary_header().serial_num(),
            name,
            owner,
        })
    }
}

/// The owners as the actor runtime's source: every poll is [`Owners::poll_changed`], and it never
/// ends, as a lost connection is an error item.
impl PollNext for Owners {
    type Item = Result<BTreeSet<String>, Error>;

    fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_changed(context).map(Some)
    }
}

/// `NameOwnerChanged` signals from the bus, for a rule to narrow by name.
fn name_changes() -> zbus::match_rule::Builder<'static> {
    MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(DBUS)
        .interface(DBUS)
        .member("NameOwnerChanged")
}

/// The owner of `name`; `None` for a name that is gone by now, or never was.
async fn owner_of(
    connection: &zbus::Connection,
    name: &str,
) -> zbus::Result<Option<OwnedUniqueName>> {
    let dbus = DBusProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    owner_on(&dbus, name).await
}

async fn owner_on(dbus: &DBusProxy<'_>, name: &str) -> zbus::Result<Option<OwnedUniqueName>> {
    match dbus.get_name_owner(BusName::try_from(name)?).await {
        Ok(owner) => Ok(Some(owner)),
        Err(error) => {
            let error = zbus::Error::from(error);
            if absent(&error) { Ok(None) } else { Err(error) }
        }
    }
}

/// The current owners of `names`: `GetNameOwner` for an exact name, `ListNames` for a namespace.
async fn read(bus: &Bus, names: &[Name]) -> zbus::Result<BTreeMap<String, OwnedUniqueName>> {
    let dbus = DBusProxy::builder(bus.connection())
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let mut candidates = BTreeSet::new();
    let mut listed = None;
    for name in names {
        match name {
            Name::Exact(exact) => {
                candidates.insert((*exact).to_owned());
            }
            Name::Namespace(_) => {
                if listed.is_none() {
                    listed = Some(dbus.list_names().await?);
                }
                candidates.extend(
                    listed
                        .iter()
                        .flatten()
                        .map(ToString::to_string)
                        .filter(|listed| name.matches(listed)),
                );
            }
        }
    }
    let mut owners = BTreeMap::new();
    for name in candidates {
        if let Some(owner) = owner_on(&dbus, &name).await? {
            owners.insert(name, owner);
        }
    }
    Ok(owners)
}

/// Resolves once any of `names` has an owner on the bus at `address`: at once if one has, or when
/// one appears. What [`any_bus_name`] waits for.
///
/// # Errors
///
/// [`Error::Connect`], [`Error::Subscribe`] and [`Error::Disconnected`], as for [`Bus::connect`]
/// and [`Owners`].
pub async fn wait_any(address: &str, names: &[Name]) -> Result<(), Error> {
    let bus = Bus::connect(address).await?;
    let mut owners = Owners::follow(&bus, names).await?;
    while owners.owners().next().is_none() {
        std::future::poll_fn(|context| owners.poll_changed(context)).await?;
    }
    Ok(())
}

/// A [`RetryWhen`] that holds once any of `names` has an owner on the bus at `address`: at once if
/// one has, or when one appears.
pub fn any_bus_name(address: &str, names: &[Name]) -> RetryWhen {
    let (address, names) = (address.to_owned(), names.to_vec());
    RetryWhen::from_future(async move { wait_any(&address, &names).await })
}

/// A [`RetryWhen`] that holds once each of `names` has an owner on the bus at `address`, awaited
/// one after the other.
pub fn every_bus_name(address: &str, names: &[Name]) -> RetryWhen {
    let (address, names) = (address.to_owned(), names.to_vec());
    RetryWhen::from_future(async move {
        for name in names {
            wait_any(&address, &[name]).await?;
        }
        Ok::<(), Error>(())
    })
}

/// Starts `name` through D-Bus activation, where it's installed but not running: the bus starts
/// the service a method call to it names, here `org.freedesktop.DBus.Peer.Ping` on `path`. Returns
/// whether it answered. Not being installed, or systemd refusing (the unit masked), is logged at
/// `debug` and returns `false`.
pub async fn activate(bus: &Bus, name: &str, path: &str) -> bool {
    let started = bus
        .connection()
        .call_method(
            Some(name),
            path,
            Some("org.freedesktop.DBus.Peer"),
            "Ping",
            &(),
        )
        .await;
    match started {
        Ok(_) => {
            debug!(name, "started");
            true
        }
        Err(error) => {
            debug!(
                name,
                error = atria_core::error_chain(&error),
                "can't be started"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique(name: &str) -> OwnedUniqueName {
        OwnedUniqueName::try_from(name).unwrap()
    }

    fn change(serial: u32, name: &str, owner: Option<&str>) -> Change {
        Change {
            serial: NonZeroU32::new(serial).unwrap(),
            name: name.to_owned(),
            owner: owner.map(unique),
        }
    }

    #[test]
    fn a_namespace_covers_its_names_and_not_their_lookalikes() {
        let namespace = Name::Namespace("org.example");
        assert!(namespace.matches("org.example"));
        assert!(namespace.matches("org.example.Daemon"));
        assert!(namespace.matches("org.example.a.b"));
        assert!(!namespace.matches("org.examples"));
        assert!(!namespace.matches("org.exampl"));
        assert!(!namespace.matches("com.org.example"));
    }

    #[test]
    fn an_exact_name_covers_itself_only() {
        let exact = Name::Exact("org.example");
        assert!(exact.matches("org.example"));
        assert!(!exact.matches("org.example.Daemon"));
    }

    #[test]
    fn the_last_change_of_a_burst_wins() {
        let mut owners = BTreeMap::from([("org.a".to_owned(), unique(":1.1"))]);
        let changed = apply(
            &mut owners,
            vec![
                change(1, "org.a", None),
                change(2, "org.a", Some(":1.2")),
                change(3, "org.b", Some(":1.3")),
                change(4, "org.b", None),
            ],
        );
        assert_eq!(owners.get("org.a"), Some(&unique(":1.2")));
        assert_eq!(owners.get("org.b"), None);
        assert_eq!(changed, BTreeSet::from(["org.a".to_owned()]));
    }

    #[test]
    fn a_change_the_read_already_shows_is_not_one() {
        let mut owners = BTreeMap::from([("org.a".to_owned(), unique(":1.1"))]);
        let changed = apply(&mut owners, vec![change(1, "org.a", Some(":1.1"))]);
        assert!(changed.is_empty());
    }

    #[test]
    fn owners_are_listed_in_name_order() {
        let mut owners = BTreeMap::new();
        apply(
            &mut owners,
            vec![
                change(1, "org.b", Some(":1.2")),
                change(2, "org.a", Some(":1.1")),
            ],
        );
        let names: Vec<_> = owners.keys().map(String::as_str).collect();
        assert_eq!(names, ["org.a", "org.b"]);
    }
}
