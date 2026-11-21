//! The secret agent: `org.freedesktop.NetworkManager.SecretAgent` on zbus, which only
//! NetworkManager may call. A `GetSecrets` is read into plain data here and handed to the run,
//! which owns the requests and answers them when the config does; the call waits meanwhile.
//!
//! # Notes
//!
//! - **D-Bus:** the run serves the agent at [`PATH`] on its own system-bus connection, which
//!   NetworkManager calls back by unique name, and registers it with
//!   `org.freedesktop.NetworkManager.AgentManager.RegisterWithCapabilities` (no capabilities: VPN
//!   secrets need their plugin's dialog; `WireGuard` is NetworkManager's own setting, not a VPN
//!   plugin's) while a shown window wants the requests.
//! - **What is asked:** `802-11-wireless-security` (`psk`, `wep-key0` to `wep-key3`,
//!   `leap-password`), `802-1x` (`password`, `private-key-password`) and `wireguard`
//!   (`private-key`, and `peers.<public key>.preshared-key` for each peer), the keys
//!   NetworkManager's hints name, else the ones the connection's settings need (`private-key` for
//!   `WireGuard`). A `WireGuard` answer sends each peer's key as an entry of `peers`, which
//!   NetworkManager matches by `public-key`. Any other setting is answered
//!   `NoSecrets` at once, as is a call without `ALLOW_INTERACTION`: the agent keeps nothing, so
//!   there is nothing to answer without the user. `SaveSecrets` and `DeleteSecrets` succeed and
//!   store nothing, as the shell keeps no secret: a secret NetworkManager leaves to an agent is
//!   asked every time.
//! - **Answers:** the user's values, `UserCanceled` when the user cancels, `AgentCanceled` when
//!   NetworkManager cancels (`CancelGetSecrets`) or asks again for the same setting of the same
//!   connection, and `NoSecrets` when the agent can't be answered any more. The reply's
//!   dictionary holds copies of the secrets which the library doesn't wipe.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use atria_core::{MAX_NAME_CHARS, Secret, bounded_line};
use tokio::sync::{mpsc, oneshot};
use zbus::message::Header;
use zbus::names::{OwnedUniqueName, UniqueName};
use zbus::{OwnedObjectPath, Variant};

use crate::dbus::SettingsDict;
use crate::state::{ConnectionRef, ConnectionUuid, SecretField, SecretReason, SecretRequest};

/// Where the agent's object is.
pub(crate) const PATH: &str = "/org/freedesktop/NetworkManager/SecretAgent";
/// What the agent calls itself when it registers: NetworkManager wants a dotted name, and
/// shows it only in its own logs.
pub(crate) const IDENTIFIER: &str = "org.atria.network";
/// `NM_SECRET_AGENT_GET_SECRETS_FLAG_ALLOW_INTERACTION`.
pub(crate) const ALLOW_INTERACTION: u32 = 0x1;
/// `NM_SECRET_AGENT_GET_SECRETS_FLAG_REQUEST_NEW`: the last secret was wrong.
pub(crate) const REQUEST_NEW: u32 = 0x2;
/// How many calls wait for the run.
const QUEUE: usize = 16;

const WIRELESS_SECURITY: &str = "802-11-wireless-security";
const EIGHT_O_TWO_ONE_X: &str = "802-1x";
const WIREGUARD: &str = "wireguard";
const PRIVATE_KEY: &str = "private-key";
const PEER_PREFIX: &str = "peers.";
const PEER_SUFFIX: &str = ".preshared-key";
/// How many characters of a peer's public key its label shows.
const PEER_LABEL_CHARS: usize = 8;

/// A call for the run to answer.
#[derive(Debug)]
pub(crate) enum Call {
    Get {
        asked: Asked,
        answer: oneshot::Sender<Result<Vec<(String, Secret)>, Refusal>>,
    },
    Cancel {
        connection_path: String,
        setting: String,
    },
}

/// What NetworkManager asked for, read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) connection: ConnectionRef,
    pub(crate) connection_path: String,
    pub(crate) setting: String,
    pub(crate) rejected: bool,
    pub(crate) fields: Vec<SecretField>,
}

/// Why a request ends without secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The user cancelled.
    UserCanceled,
    /// There is nothing to ask, or nobody to ask.
    NoSecrets,
    /// NetworkManager cancelled, or asks again.
    AgentCanceled,
}

/// The agent's errors: NetworkManager's own error domain for secret agents.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.NetworkManager.SecretAgent")]
pub(crate) enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    UserCanceled(String),
    NoSecrets(String),
    AgentCanceled(String),
    PermissionDenied(String),
    Failed(String),
}

impl From<Refusal> for AgentError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::UserCanceled => Self::UserCanceled("the user cancelled".into()),
            Refusal::NoSecrets => Self::NoSecrets("no secrets to give".into()),
            Refusal::AgentCanceled => Self::AgentCanceled("the request was cancelled".into()),
        }
    }
}

/// The interface object; it lives in the connection's object server.
#[derive(Debug)]
pub(crate) struct Server {
    calls: mpsc::Sender<Call>,
    /// The unique name of NetworkManager's connection: the only caller let in.
    networkmanager: Arc<Mutex<OwnedUniqueName>>,
}

/// The channel the server's calls arrive on, and the server that fills it.
pub(crate) fn server(
    networkmanager: Arc<Mutex<OwnedUniqueName>>,
) -> (Server, mpsc::Receiver<Call>) {
    let (calls, received) = mpsc::channel(QUEUE);
    (
        Server {
            calls,
            networkmanager,
        },
        received,
    )
}

impl Server {
    /// Refuses anyone but NetworkManager: whoever could call `GetSecrets` could put up a dialog
    /// that reads like NetworkManager's, and `CancelGetSecrets` could dismiss the real one.
    fn only_networkmanager(&self, header: &Header<'_>) -> Result<(), AgentError> {
        let owner = self
            .networkmanager
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let caller = header.sender().map(UniqueName::as_str);
        if caller == Some(owner.as_str()) {
            return Ok(());
        }
        tracing::warn!(
            caller,
            "a call to the secret agent from someone but NetworkManager: refused"
        );
        Err(AgentError::PermissionDenied(
            "only NetworkManager may call the agent".into(),
        ))
    }
}

#[zbus::interface(name = "org.freedesktop.NetworkManager.SecretAgent")]
#[expect(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "zbus serves every method of the interface as a future; these only answer"
)]
impl Server {
    /// Answers once the user typed the secrets or cancelled, or NetworkManager cancelled: after
    /// minutes, if the user takes that long.
    async fn get_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection: SettingsDict,
        connection_path: OwnedObjectPath,
        setting_name: String,
        hints: Vec<String>,
        flags: u32,
    ) -> Result<HashMap<String, HashMap<String, Variant<'static>>>, AgentError> {
        self.only_networkmanager(&header)?;
        if flags & ALLOW_INTERACTION == 0 {
            return Err(Refusal::NoSecrets.into());
        }
        let Some(fields) = fields(&setting_name, &connection, &hints) else {
            return Err(Refusal::NoSecrets.into());
        };
        let asked = Asked {
            connection: connection_ref(&connection),
            connection_path: connection_path.to_string(),
            setting: setting_name.clone(),
            rejected: flags & REQUEST_NEW != 0,
            fields,
        };
        let (answer, answered) = oneshot::channel();
        self.calls
            .try_send(Call::Get { asked, answer })
            .map_err(|_full_or_closed| restarting())?;
        let values = answered
            .await
            .map_err(|_dropped| restarting())?
            .map_err(AgentError::from)?;
        Ok(HashMap::from([(setting_name, reply_setting(&values))]))
    }

    async fn cancel_get_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection_path: OwnedObjectPath,
        setting_name: String,
    ) -> Result<(), AgentError> {
        self.only_networkmanager(&header)?;
        self.calls
            .try_send(Call::Cancel {
                connection_path: connection_path.to_string(),
                setting: setting_name,
            })
            .map_err(|_full_or_closed| restarting())
    }

    /// Succeeds without keeping anything: secrets the agent is asked for are asked every time.
    async fn save_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection: SettingsDict,
        connection_path: OwnedObjectPath,
    ) -> Result<(), AgentError> {
        self.only_networkmanager(&header)?;
        tracing::debug!(%connection_path, settings = connection.len(), "keeps no secrets");
        Ok(())
    }

    /// Succeeds: there is nothing kept to delete.
    async fn delete_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection: SettingsDict,
        connection_path: OwnedObjectPath,
    ) -> Result<(), AgentError> {
        self.only_networkmanager(&header)?;
        tracing::debug!(%connection_path, settings = connection.len(), "has no secrets to delete");
        Ok(())
    }
}

/// One setting's dictionary for the reply: a peer's pre-shared key
/// (`peers.<public key>.preshared-key`) goes into `peers`, an `aa{sv}` of one `public-key` and
/// `preshared-key` dictionary per peer, as NetworkManager's `WireGuard` setting reads it; every
/// other key is a string.
fn reply_setting(values: &[(String, Secret)]) -> HashMap<String, Variant<'static>> {
    let mut setting = HashMap::new();
    let mut peers: Vec<HashMap<String, Variant<'static>>> = Vec::new();
    for (key, secret) in values {
        let secret = Variant::from(secret.expose().to_owned());
        match peer_of(key) {
            Some(public_key) => peers.push(HashMap::from([
                (
                    "public-key".to_owned(),
                    Variant::from(public_key.to_owned()),
                ),
                ("preshared-key".to_owned(), secret),
            ])),
            None => {
                setting.insert(key.clone(), secret);
            }
        }
    }
    if !peers.is_empty() {
        setting.insert("peers".to_owned(), Variant::from(peers));
    }
    setting
}

/// The public key of a field key `peers.<public key>.preshared-key`; `None` for any other key.
fn peer_of(key: &str) -> Option<&str> {
    key.strip_prefix(PEER_PREFIX)?
        .strip_suffix(PEER_SUFFIX)
        .filter(|public_key| !public_key.is_empty())
}

/// The run that answers calls has ended; the runtime starts a new one with a new connection.
fn restarting() -> AgentError {
    AgentError::Failed("the secret agent is restarting".into())
}

/// The connection's name and UUID from its `connection` setting; empty where it has none.
fn connection_ref(connection: &SettingsDict) -> ConnectionRef {
    let text = |key: &str| {
        text(connection, "connection", key)
            .map(|text| bounded_line(text, MAX_NAME_CHARS))
            .unwrap_or_default()
    };
    ConnectionRef {
        id: text("id"),
        uuid: ConnectionUuid(text("uuid")),
    }
}

fn text<'a>(connection: &'a SettingsDict, setting: &str, key: &str) -> Option<&'a str> {
    let value: &Variant<'_> = connection.get(setting)?.get(key)?;
    <&str>::try_from(value).ok()
}

/// The values to ask for to complete `setting`, in order; `None` for a setting this agent doesn't
/// serve. NetworkManager's `hints` name the secrets it needs; without a known one the
/// connection's own settings decide.
pub(crate) fn fields(
    setting: &str,
    connection: &SettingsDict,
    hints: &[String],
) -> Option<Vec<SecretField>> {
    if setting == WIREGUARD {
        return Some(wireguard_fields(hints));
    }
    let known: &[&str] = match setting {
        WIRELESS_SECURITY => &[
            "psk",
            "wep-key0",
            "wep-key1",
            "wep-key2",
            "wep-key3",
            "leap-password",
        ],
        EIGHT_O_TWO_ONE_X => &["password", "private-key-password"],
        _ => return None,
    };
    let mut keys: Vec<&str> = Vec::new();
    for hint in hints {
        if let Some(key) = known.iter().find(|key| **key == hint.as_str())
            && !keys.contains(key)
        {
            keys.push(key);
        }
    }
    if keys.is_empty() {
        keys.push(match setting {
            WIRELESS_SECURITY => needed_wireless(connection),
            _ => needed_8021x(connection),
        });
    }
    Some(keys.into_iter().map(field).collect())
}

/// `private-key` and each peer's pre-shared key the hints name, in order; `private-key` alone
/// when they name none, as `nmcli` asks.
fn wireguard_fields(hints: &[String]) -> Vec<SecretField> {
    let mut keys: Vec<&str> = Vec::new();
    for hint in hints {
        let hint = hint.as_str();
        if (hint == PRIVATE_KEY || peer_of(hint).is_some()) && !keys.contains(&hint) {
            keys.push(hint);
        }
    }
    if keys.is_empty() {
        keys.push(PRIVATE_KEY);
    }
    keys.into_iter().map(field).collect()
}

/// The secret a Wi-Fi connection's own settings need when NetworkManager names none.
fn needed_wireless(connection: &SettingsDict) -> &'static str {
    if text(connection, WIRELESS_SECURITY, "auth-alg") == Some("leap") {
        return "leap-password";
    }
    if text(connection, WIRELESS_SECURITY, "key-mgmt") == Some("none") {
        let index = connection
            .get(WIRELESS_SECURITY)
            .and_then(|security| security.get("wep-tx-keyidx"))
            .and_then(|index| u32::try_from(index).ok());
        return match index {
            Some(1) => "wep-key1",
            Some(2) => "wep-key2",
            Some(3) => "wep-key3",
            _ => "wep-key0",
        };
    }
    "psk"
}

/// The secret an 802.1X connection's EAP method needs when NetworkManager names none: TLS
/// authenticates with a certificate, whose key's password is asked; every other method asks the
/// account's password.
fn needed_8021x(connection: &SettingsDict) -> &'static str {
    let first: Option<String> = connection
        .get(EIGHT_O_TWO_ONE_X)
        .and_then(|setting| setting.get("eap"))
        .and_then(|eap| Vec::<String>::try_from(eap.clone()).ok())
        .and_then(|methods| methods.into_iter().next());
    if first.as_deref() == Some("tls") {
        "private-key-password"
    } else {
        "password"
    }
}

fn field(key: &str) -> SecretField {
    if let Some(public_key) = peer_of(key) {
        let start: String = public_key.chars().take(PEER_LABEL_CHARS).collect();
        return SecretField {
            key: key.to_owned(),
            label: bounded_line(format!("Pre-shared key ({start}…)"), MAX_NAME_CHARS),
            secret: true,
        };
    }
    let label = match key {
        PRIVATE_KEY => "Private key",
        "wep-key0" => "WEP key 1",
        "wep-key1" => "WEP key 2",
        "wep-key2" => "WEP key 3",
        "wep-key3" => "WEP key 4",
        "leap-password" => "LEAP password",
        "private-key-password" => "Private key password",
        _ => "Password",
    };
    SecretField {
        key: key.to_owned(),
        label: label.to_owned(),
        secret: true,
    }
}

/// Where an answer goes.
type Answer = oneshot::Sender<Result<Vec<(String, Secret)>, Refusal>>;

/// The requests being asked of the user, with where each one's `GetSecrets` waits.
#[derive(Debug)]
pub(crate) struct Requests {
    /// The number of the last request, kept across runs so that ids don't repeat.
    last_id: Arc<AtomicU64>,
    pending: Vec<Pending>,
}

#[derive(Debug)]
struct Pending {
    request: SecretRequest,
    connection_path: String,
    answer: Answer,
}

/// The most requests held at once; NetworkManager asks for one per connection it activates.
const MAX_PENDING: usize = 8;

impl Requests {
    pub(crate) fn new(last_id: Arc<AtomicU64>) -> Self {
        Self {
            last_id,
            pending: Vec::new(),
        }
    }

    /// What the state shows, oldest first.
    pub(crate) fn published(&self) -> Vec<SecretRequest> {
        self.pending
            .iter()
            .map(|pending| pending.request.clone())
            .collect()
    }

    /// Takes a request. One for the setting of a connection that is asked already replaces the
    /// older one, which NetworkManager has given up on; too many at once are refused.
    pub(crate) fn ask(&mut self, asked: Asked, answer: Answer) {
        self.cancel_setting(&asked.connection_path, &asked.setting);
        if self.pending.len() >= MAX_PENDING {
            // the caller may be gone, which leaves no one to tell
            answer.send(Err(Refusal::NoSecrets)).unwrap_or_default();
            return;
        }
        let id = self
            .last_id
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        self.pending.push(Pending {
            request: SecretRequest {
                id,
                connection: asked.connection,
                setting: asked.setting,
                reason: if asked.rejected {
                    SecretReason::Rejected
                } else {
                    SecretReason::Missing
                },
                fields: asked.fields,
            },
            connection_path: asked.connection_path,
            answer,
        });
    }

    /// Gives request `id` the user's values, in the order of its fields. Whether it was answered:
    /// it isn't when there is no such request, when the number of values isn't the number of
    /// fields, or when one is empty, which no secret is; it stays asked then.
    pub(crate) fn answer(&mut self, id: u64, values: Vec<Secret>) -> bool {
        let Some(position) = self
            .pending
            .iter()
            .position(|pending| pending.request.id == id)
        else {
            return false;
        };
        let fits = self.pending.get(position).is_some_and(|pending| {
            values.len() == pending.request.fields.len() && !values.iter().any(Secret::is_empty)
        });
        if !fits {
            return false;
        }
        let pending = self.pending.remove(position);
        let keyed = pending
            .request
            .fields
            .into_iter()
            .map(|field| field.key)
            .zip(values)
            .collect();
        pending.answer.send(Ok(keyed)).unwrap_or_default();
        true
    }

    /// Ends request `id` with `refusal`; whether there was one.
    pub(crate) fn end(&mut self, id: u64, refusal: Refusal) -> bool {
        let Some(position) = self
            .pending
            .iter()
            .position(|pending| pending.request.id == id)
        else {
            return false;
        };
        self.pending
            .remove(position)
            .answer
            .send(Err(refusal))
            .unwrap_or_default();
        true
    }

    /// NetworkManager gave up on the secrets of `setting` of the connection at `connection_path`.
    pub(crate) fn cancel_setting(&mut self, connection_path: &str, setting: &str) {
        let (cancelled, kept) =
            std::mem::take(&mut self.pending)
                .into_iter()
                .partition(|pending| {
                    pending.connection_path == connection_path && pending.request.setting == setting
                });
        self.pending = kept;
        for pending in cancelled {
            pending
                .answer
                .send(Err(Refusal::AgentCanceled))
                .unwrap_or_default();
        }
    }

    /// Ends every request with `refusal`.
    pub(crate) fn end_all(&mut self, refusal: Refusal) {
        for pending in std::mem::take(&mut self.pending) {
            pending.answer.send(Err(refusal)).unwrap_or_default();
        }
    }
}

/// A dictionary of one setting, for tests.
#[cfg(test)]
fn dict(settings: &[(&str, &[(&str, Variant<'static>)])]) -> SettingsDict {
    use zbus::OwnedVariant;

    settings
        .iter()
        .map(|(setting, properties)| {
            let properties = properties
                .iter()
                .map(|(key, value)| {
                    let value = OwnedVariant::try_from(value.clone()).unwrap();
                    ((*key).to_owned(), value)
                })
                .collect();
            ((*setting).to_owned(), properties)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(fields: Option<Vec<SecretField>>) -> Vec<String> {
        fields
            .unwrap_or_default()
            .into_iter()
            .map(|field| field.key)
            .collect()
    }

    #[test]
    fn hints_name_the_fields_and_only_known_keys_count() {
        let none = SettingsDict::new();
        let hints = |hints: &[&str]| {
            hints
                .iter()
                .map(|hint| (*hint).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(fields(
                WIRELESS_SECURITY,
                &none,
                &hints(&["wep-key2", "bogus", "wep-key2"])
            )),
            ["wep-key2"]
        );
        assert_eq!(
            keys(fields(
                EIGHT_O_TWO_ONE_X,
                &none,
                &hints(&["private-key-password", "password"])
            )),
            ["private-key-password", "password"]
        );
    }

    #[test]
    fn without_a_hint_the_connection_decides() {
        let none = SettingsDict::new();
        assert_eq!(keys(fields(WIRELESS_SECURITY, &none, &[])), ["psk"]);
        assert_eq!(keys(fields(EIGHT_O_TWO_ONE_X, &none, &[])), ["password"]);
        let wep = dict(&[(
            WIRELESS_SECURITY,
            &[
                ("key-mgmt", Variant::from("none")),
                ("wep-tx-keyidx", Variant::from(2_u32)),
            ],
        )]);
        assert_eq!(keys(fields(WIRELESS_SECURITY, &wep, &[])), ["wep-key2"]);
        let leap = dict(&[(WIRELESS_SECURITY, &[("auth-alg", Variant::from("leap"))])]);
        assert_eq!(
            keys(fields(WIRELESS_SECURITY, &leap, &[])),
            ["leap-password"]
        );
    }

    #[test]
    fn without_a_hint_an_8021x_connection_asks_what_its_eap_method_needs() {
        let eap = |methods: &[&str]| {
            let methods: Vec<String> = methods.iter().map(|method| (*method).to_owned()).collect();
            dict(&[(EIGHT_O_TWO_ONE_X, &[("eap", Variant::from(methods))])])
        };
        assert_eq!(
            keys(fields(EIGHT_O_TWO_ONE_X, &eap(&["tls"]), &[])),
            ["private-key-password"]
        );
        for methods in [&["peap"][..], &["ttls"], &["pwd", "tls"]] {
            assert_eq!(
                keys(fields(EIGHT_O_TWO_ONE_X, &eap(methods), &[])),
                ["password"],
                "{methods:?}"
            );
        }
    }

    #[test]
    fn a_setting_the_agent_doesnt_serve_has_no_fields() {
        let none = SettingsDict::new();
        assert!(fields("vpn", &none, &[]).is_none());
        assert!(fields("gsm", &none, &["password".to_owned()]).is_none());
    }

    const PEER_A: &str = "aGVsbG8gd29ybGQgdGhpcyBpcyBub3QgYSByZWFsIGtleQ=";
    const PEER_B: &str = "YW5vdGhlciBtYWRlIHVwIGtleSBmb3IgdGVzdGluZyAxMg=";

    fn peer_key(public_key: &str) -> String {
        format!("peers.{public_key}.preshared-key")
    }

    #[test]
    fn wireguard_hints_name_the_key_and_each_peer() {
        let none = SettingsDict::new();
        let hints = vec![
            "private-key".to_owned(),
            peer_key(PEER_A),
            peer_key(PEER_B),
            peer_key(PEER_A),
            "bogus".to_owned(),
            "peers..preshared-key".to_owned(),
            format!("peers.{PEER_A}.endpoint"),
        ];
        assert_eq!(
            keys(fields(WIREGUARD, &none, &hints)),
            ["private-key".to_owned(), peer_key(PEER_A), peer_key(PEER_B)]
        );
        assert_eq!(keys(fields(WIREGUARD, &none, &[])), ["private-key"]);
    }

    #[test]
    fn wireguard_labels_show_the_start_of_a_peers_key() {
        assert_eq!(field("private-key").label, "Private key");
        let peer = field(&peer_key(PEER_A));
        assert_eq!(peer.label, "Pre-shared key (aGVsbG8g…)");
        assert!(peer.secret);
    }

    #[test]
    fn a_wifi_reply_is_a_plain_string() {
        let setting = reply_setting(&[("psk".to_owned(), Secret::from("hunter22"))]);
        assert_eq!(setting.len(), 1);
        assert_eq!(
            setting
                .get("psk")
                .and_then(|psk| <&str>::try_from(psk).ok()),
            Some("hunter22")
        );
    }

    #[test]
    fn a_wireguard_reply_puts_the_peers_keys_in_peers() {
        let setting = reply_setting(&[
            ("private-key".to_owned(), Secret::from("priv")),
            (peer_key(PEER_A), Secret::from("psk-a")),
            (peer_key(PEER_B), Secret::from("psk-b")),
        ]);
        assert_eq!(
            setting
                .get("private-key")
                .and_then(|key| <&str>::try_from(key).ok()),
            Some("priv")
        );
        let peers = &setting["peers"];
        assert_eq!(peers.value_signature().to_string(), "aa{sv}");
        let peers: Vec<HashMap<String, Variant<'_>>> = peers.clone().try_into().unwrap();
        let read = |peer: &HashMap<String, Variant<'_>>, key: &str| {
            peer.get(key)
                .and_then(|value| <&str>::try_from(value).ok())
                .map(str::to_owned)
        };
        assert_eq!(peers.len(), 2);
        assert_eq!(read(&peers[0], "public-key").as_deref(), Some(PEER_A));
        assert_eq!(read(&peers[0], "preshared-key").as_deref(), Some("psk-a"));
        assert_eq!(read(&peers[1], "public-key").as_deref(), Some(PEER_B));
        assert_eq!(read(&peers[1], "preshared-key").as_deref(), Some("psk-b"));
    }

    #[test]
    fn the_connection_is_named_by_its_setting() {
        let connection = dict(&[(
            "connection",
            &[
                ("id", Variant::from("Home\nWi-Fi")),
                ("uuid", Variant::from("8f2d")),
            ],
        )]);
        let named = connection_ref(&connection);
        assert_eq!(
            (named.id.as_str(), named.uuid.0.as_str()),
            ("Home Wi-Fi", "8f2d")
        );
        assert_eq!(connection_ref(&SettingsDict::new()).id, "");
    }
}
