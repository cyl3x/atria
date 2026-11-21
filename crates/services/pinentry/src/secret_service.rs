//! The lookup that answers a request from the Secret Service, as pinentry-gnome3 does with
//! libsecret: schema `org.gnupg.Passphrase`, attribute `keygrip` the request's keyinfo.
//!
//! A locked database is unlocked through the password manager's own prompt, as libsecret's
//! `secret_service_lookup` does: `KeePassXC` blocks `SearchItems` on its unlock dialog, and a
//! service that doesn't returns the item as locked, to be unlocked with `Unlock` and, if it names
//! one, a `Prompt`. Only the presence of a service has a short deadline; the rest waits for the
//! user, up to the request's own timeout. The session is `plain`, so the secret crosses the
//! session bus unencrypted, which any process of the user could ask for as well.
//!
//! The same schema is written after the user asked for it ([`store`]) and deleted after gpg-agent
//! refused what was stored ([`clear`]), as pinentry-gnome3 does. A password manager may ask the
//! user to confirm a deletion (`KeePassXC` always does): `Item.Delete` returns a prompt that does
//! the deleting once it runs, so [`clear`] runs it, and waits for it as long as it takes, in the
//! background. Deleting and storing take turns, so a deletion that waits for its confirmation
//! can't remove what the user saved meanwhile.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_core::Stream;
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};
use tracing::debug;
use zbus::fdo::DBusProxy;
use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};
use zeroize::{Zeroize, Zeroizing};

use crate::request::Secret;

/// How long connecting and finding out whether a Secret Service exists get. Past it the dialog
/// shows; nothing else about a lookup has such a deadline.
pub(crate) const PRESENCE_DEADLINE: Duration = Duration::from_secs(1);

const SERVICE_NAME: &str = "org.freedesktop.secrets";
const NO_PROMPT: &str = "/";

const SCHEMA: &str = "org.gnupg.Passphrase";
const STORED_BY: &str = "atria";
const DEFAULT_COLLECTION: &str = "default";
const CONTENT_TYPE: &str = "text/plain; charset=utf8";
const ITEM_LABEL: &str = "org.freedesktop.Secret.Item.Label";
const ITEM_ATTRIBUTES: &str = "org.freedesktop.Secret.Item.Attributes";

/// How long deleting a refused passphrase holds the dialog back: a password manager that asks the
/// user to confirm (`KeePassXC`) would hold it for as long as that takes otherwise. The deletion
/// goes on without the dialog waiting for it.
pub(crate) const CLEAR_DEADLINE: Duration = Duration::from_secs(1);

/// A Secret Service secret: the session, parameters, value and content type.
type Wire = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Service",
    default_service = "org.freedesktop.secrets",
    default_path = "/org/freedesktop/secrets"
)]
trait SecretService {
    fn open_session(
        &self,
        algorithm: &str,
        input: &Variant<'_>,
    ) -> zbus::Result<(OwnedVariant, OwnedObjectPath)>;

    fn search_items(
        &self,
        attributes: HashMap<&str, &str>,
    ) -> zbus::Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)>;

    fn unlock(
        &self,
        objects: Vec<ObjectPath<'_>>,
    ) -> zbus::Result<(Vec<OwnedObjectPath>, OwnedObjectPath)>;

    fn read_alias(&self, name: &str) -> zbus::Result<OwnedObjectPath>;

    fn get_secrets(
        &self,
        items: Vec<ObjectPath<'_>>,
        session: &ObjectPath<'_>,
    ) -> zbus::Result<HashMap<OwnedObjectPath, Wire>>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Collection",
    default_service = "org.freedesktop.secrets"
)]
trait SecretCollection {
    fn create_item(
        &self,
        properties: HashMap<&str, Variant<'_>>,
        secret: &Wire,
        replace: bool,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;

    #[zbus(property)]
    fn locked(&self) -> zbus::Result<bool>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Item",
    default_service = "org.freedesktop.secrets"
)]
trait SecretItem {
    fn delete(&self) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Prompt",
    default_service = "org.freedesktop.secrets"
)]
trait SecretPrompt {
    fn prompt(&self, window_id: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    fn completed(&self, dismissed: bool, result: OwnedVariant) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Session",
    default_service = "org.freedesktop.secrets"
)]
trait SecretSession {
    fn close(&self) -> zbus::Result<()>;
}

/// What asking the Secret Service about a request came to.
pub(crate) struct Found {
    /// The stored passphrase; `None` for a cancelled or dismissed unlock, a missing item, or any
    /// error.
    pub secret: Option<Secret>,
    /// Whether a Secret Service is there: the dialog may offer to store a passphrase in it.
    pub present: bool,
}

/// The passphrase the Secret Service at `address` stores for `keyinfo`, unlocking it through the
/// service's own prompt if it is locked. Ends at `deadline` (when the request's own timeout is
/// up, if it has one); a failure is logged at debug level without the key or the secret.
pub(crate) async fn lookup(address: &str, keyinfo: &str, deadline: Option<Instant>) -> Found {
    let outcome = match connect_if_present(address).await {
        Ok(Some(connection)) => {
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            within(left, fetch(&connection, keyinfo)).await
        }
        Ok(None) => {
            debug!("no Secret Service on the bus");
            return Found {
                secret: None,
                present: false,
            };
        }
        Err(error) => {
            debug!(
                error = &*error as &dyn std::error::Error,
                "the Secret Service lookup failed"
            );
            return Found {
                secret: None,
                present: false,
            };
        }
    };
    let secret = match outcome {
        Some(Ok(found)) => found,
        Some(Err(error)) => {
            debug!(
                error = &*error as &dyn std::error::Error,
                "the Secret Service lookup failed"
            );
            None
        }
        None => {
            debug!("the Secret Service lookup ran out of time");
            None
        }
    };
    Found {
        secret,
        present: true,
    }
}

/// What clearing a refused passphrase's items came to.
pub(crate) struct Cleared {
    /// Whether a Secret Service is there: the dialog may offer to store a passphrase in it.
    pub present: bool,
    /// The deletion, when it takes longer than [`CLEAR_DEADLINE`]: it goes on without the dialog
    /// waiting for it, on a task of the caller's.
    pub rest: Option<Rest>,
}

/// A deletion that goes on in the background.
pub(crate) type Rest = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Deletes the unlocked items stored for `keyinfo`, so a passphrase gpg-agent refused doesn't come
/// back, taking its turn among `writes`. Never unlocks, and gives the caller [`CLEAR_DEADLINE`]
/// before the rest of the deletion becomes its background work; a failure is logged at debug level
/// without the key.
pub(crate) async fn clear(address: &str, keyinfo: &str, writes: Arc<Mutex<()>>) -> Cleared {
    let connection = match connect_if_present(address).await {
        Ok(Some(connection)) => connection,
        Ok(None) => {
            return Cleared {
                present: false,
                rest: None,
            };
        }
        Err(error) => {
            debug!(
                error = &*error as &dyn std::error::Error,
                "the Secret Service clearing failed"
            );
            return Cleared {
                present: false,
                rest: None,
            };
        }
    };
    let keyinfo = keyinfo.to_owned();
    let mut deleting: Rest = Box::pin(async move {
        let _turn = writes.lock().await;
        if let Err(error) = delete_items(&connection, &keyinfo).await {
            debug!(
                error = &*error as &dyn std::error::Error,
                "the Secret Service clearing failed"
            );
        }
    });
    let rest = match timeout(CLEAR_DEADLINE, &mut deleting).await {
        Ok(()) => None,
        Err(_elapsed) => {
            debug!("the Secret Service clearing takes a while: the dialog shows meanwhile");
            Some(deleting)
        }
    };
    Cleared {
        present: true,
        rest,
    }
}

async fn delete_items(connection: &Connection, keyinfo: &str) -> Result<(), Failure> {
    let service = SecretServiceProxy::new(connection).await?;
    let attributes = HashMap::from([("xdg:schema", SCHEMA), ("keygrip", keyinfo)]);
    let (unlocked, _locked) = service.search_items(attributes).await?;
    for item in unlocked {
        let prompt = SecretItemProxy::builder(connection)
            .path(&item.as_ref())
            .build()
            .await?
            .delete()
            .await?;
        // the item goes once the prompt ran, as it does for a created one
        if prompt.as_str() != NO_PROMPT {
            run_prompt(connection, &prompt).await?;
        }
    }
    Ok(())
}

/// Stores `secret` for `keyinfo` in the default collection, replacing what is there, unlocking the
/// collection through the service's prompt if it is locked, after the deletions that came before
/// it ([`clear`]). Waits for the user as long as that takes; a failure, or no default collection,
/// is logged at debug level without the key or the secret.
pub(crate) async fn store(address: &str, keyinfo: &str, secret: Secret, writes: Arc<Mutex<()>>) {
    let stored = async {
        let _turn = writes.lock().await;
        let Some(connection) = connect_if_present(address).await? else {
            debug!("no Secret Service on the bus");
            return Ok(());
        };
        save(&connection, keyinfo, &secret).await
    };
    if let Err(error) = stored.await {
        debug!(
            error = &*error as &dyn std::error::Error,
            "storing the passphrase in the Secret Service failed"
        );
    }
}

async fn save(connection: &Connection, keyinfo: &str, secret: &Secret) -> Result<(), Failure> {
    let service = SecretServiceProxy::new(connection).await?;
    let collection = service.read_alias(DEFAULT_COLLECTION).await?;
    if collection.as_str() == NO_PROMPT {
        debug!("the Secret Service has no default collection");
        return Ok(());
    }
    let collection_proxy = SecretCollectionProxy::builder(connection)
        .path(&collection.as_ref())
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    if collection_proxy.locked().await?
        && !unlock(connection, &service, std::slice::from_ref(&collection)).await?
    {
        return Ok(());
    }
    let (_output, session) = service.open_session("plain", &Variant::from("")).await?;
    let attributes = HashMap::from([
        ("xdg:schema", SCHEMA),
        ("keygrip", keyinfo),
        ("stored-by", STORED_BY),
    ]);
    let properties = HashMap::from([
        (ITEM_LABEL, Variant::from(format!("GnuPG: {keyinfo}"))),
        (ITEM_ATTRIBUTES, Variant::from(attributes)),
    ]);
    let mut wire: Wire = (
        session.clone(),
        Vec::new(),
        secret.expose().as_bytes().to_vec(),
        CONTENT_TYPE.to_owned(),
    );
    let created = collection_proxy.create_item(properties, &wire, true).await;
    wire.2.zeroize();
    // a session that stays is dropped with the connection, so a failed close changes nothing
    drop(close(connection, &session).await);
    let (_item, prompt) = created?;
    if prompt.as_str() != NO_PROMPT {
        run_prompt(connection, &prompt).await?;
    }
    Ok(())
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// `future`, or `None` once `limit` is past; no limit waits as long as it takes.
async fn within<T>(limit: Option<Duration>, future: impl Future<Output = T>) -> Option<T> {
    match limit {
        Some(limit) => timeout(limit, future).await.ok(),
        None => Some(future.await),
    }
}

/// A connection to the bus at `address`, if a Secret Service is there or can be started, all within
/// [`PRESENCE_DEADLINE`]. The connection has no method timeout: unlocking waits for the user.
async fn connect_if_present(address: &str) -> Result<Option<Connection>, Failure> {
    let present = async {
        let connection = zbus::connection::Builder::address(address).build().await?;
        let bus = DBusProxy::new(&connection).await?;
        let name = zbus::names::BusName::try_from(SERVICE_NAME)?;
        let found = bus.name_has_owner(name).await?
            || bus
                .list_activatable_names()
                .await?
                .iter()
                .any(|activatable| activatable.as_str() == SERVICE_NAME);
        Ok::<_, Failure>(found.then_some(connection))
    };
    timeout(PRESENCE_DEADLINE, present)
        .await
        .unwrap_or_else(|_elapsed| Ok(None))
}

async fn fetch(connection: &Connection, keyinfo: &str) -> Result<Option<Secret>, Failure> {
    let service = SecretServiceProxy::new(connection).await?;
    let attributes = HashMap::from([("xdg:schema", SCHEMA), ("keygrip", keyinfo)]);
    let (unlocked, locked) = service.search_items(attributes).await?;
    let item = match (unlocked.into_iter().next(), locked) {
        (Some(item), _) => item,
        (None, locked) => {
            let Some(item) = locked.first().cloned() else {
                return Ok(None);
            };
            if !unlock(connection, &service, &locked).await? {
                return Ok(None);
            }
            item
        }
    };
    let (_output, session) = service.open_session("plain", &Variant::from("")).await?;
    let secrets = service
        .get_secrets(vec![item.as_ref()], &session.as_ref())
        .await;
    // the lookup is done whether or not the secret came; a session that stays is dropped with
    // the connection, so a failed close changes nothing
    drop(close(connection, &session).await);
    let mut secrets = secrets?;
    let Some((_session, _parameters, value, _content_type)) = secrets.remove(&item) else {
        return Ok(None);
    };
    let value = Zeroizing::new(value);
    Ok(std::str::from_utf8(&value).ok().map(Secret::from))
}

/// Unlocks `locked`, through the service's prompt if it names one; false when the user dismissed
/// it.
async fn unlock(
    connection: &Connection,
    service: &SecretServiceProxy<'_>,
    locked: &[OwnedObjectPath],
) -> Result<bool, Failure> {
    let objects = locked.iter().map(|path| path.as_ref()).collect();
    let (_unlocked, prompt) = service.unlock(objects).await?;
    if prompt.as_str() == NO_PROMPT {
        return Ok(true);
    }
    run_prompt(connection, &prompt).await
}

/// Runs the service's `prompt` and waits for it to complete; false when the user dismissed it.
async fn run_prompt(connection: &Connection, prompt: &OwnedObjectPath) -> Result<bool, Failure> {
    let prompt = SecretPromptProxy::builder(connection)
        .path(&prompt.as_ref())
        .build()
        .await?;
    // subscribed before the call: a prompt that finishes at once must not be missed
    let mut completed = prompt.receive_completed().await?;
    prompt.prompt("").await?;
    let signal = std::future::poll_fn(|context| Pin::new(&mut completed).poll_next(context)).await;
    let Some(signal) = signal else {
        return Ok(false);
    };
    Ok(!signal.args()?.dismissed)
}

async fn close(connection: &Connection, session: &OwnedObjectPath) -> zbus::Result<()> {
    SecretSessionProxy::builder(connection)
        .path(&session.as_ref())
        .build()
        .await?
        .close()
        .await
}
