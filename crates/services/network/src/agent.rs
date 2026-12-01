//! The secret agent: `org.freedesktop.NetworkManager.SecretAgent` on zbus, which only
//! NetworkManager may call. A `GetSecrets` is read into plain data here and asked of the run,
//! which keeps the requests and answers them when the config does; the call waits meanwhile.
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
use std::sync::{Arc, Mutex, PoisonError};

use atria_core::actor::{Asker, NoAnswer, Requests};
use atria_core::{MAX_NAME_CHARS, Secret, bounded_line};
use tokio::sync::broadcast::{self, error::RecvError};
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
/// The most requests held at once; NetworkManager asks for one per connection it activates.
pub(crate) const MAX_PENDING: usize = 8;
/// How many cancellations wait for the calls they end.
const CANCELS: usize = 16;

const WIRELESS_SECURITY: &str = "802-11-wireless-security";
const EIGHT_O_TWO_ONE_X: &str = "802-1x";
const WIREGUARD: &str = "wireguard";
const PRIVATE_KEY: &str = "private-key";
const PEER_PREFIX: &str = "peers.";
const PEER_SUFFIX: &str = ".preshared-key";
/// How many characters of a peer's public key its label shows.
const PEER_LABEL_CHARS: usize = 8;

/// What NetworkManager asked for, read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SecretAsk {
    pub(crate) connection: ConnectionRef,
    pub(crate) connection_path: String,
    pub(crate) setting: String,
    pub(crate) rejected: bool,
    pub(crate) fields: Vec<SecretField>,
}

/// The requests for secrets that wait for the user.
pub(crate) type Secrets = Requests<SecretAsk, Vec<(String, Secret)>, Refusal>;

impl SecretAsk {
    /// What the state shows of the request numbered `id`.
    pub(crate) fn request(&self, id: u64) -> SecretRequest {
        SecretRequest {
            id,
            connection: self.connection.clone(),
            setting: self.setting.clone(),
            reason: if self.rejected {
                SecretReason::Rejected
            } else {
                SecretReason::Missing
            },
            fields: self.fields.clone(),
        }
    }

    /// Whether `other` asks for the same setting of the same connection, which replaces this one:
    /// NetworkManager has given up on it.
    pub(crate) fn same_setting(&self, other: &Self) -> bool {
        self.connection_path == other.connection_path && self.setting == other.setting
    }

    /// The user's `values`, keyed by the fields, if there is one for each field and none is empty,
    /// which no secret is.
    pub(crate) fn keyed(&self, values: Vec<Secret>) -> Option<Vec<(String, Secret)>> {
        let fits = values.len() == self.fields.len() && !values.iter().any(Secret::is_empty);
        fits.then(|| {
            let keys = self.fields.iter().map(|field| field.key.clone());
            keys.zip(values).collect()
        })
    }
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
    asker: Asker<SecretAsk, Vec<(String, Secret)>, Refusal>,
    /// The unique name of NetworkManager's connection: the only caller let in.
    networkmanager: Arc<Mutex<OwnedUniqueName>>,
    /// The connection path and setting of each `CancelGetSecrets`, for the calls that wait.
    cancelled: broadcast::Sender<(String, String)>,
}

impl Server {
    pub(crate) fn new(
        asker: Asker<SecretAsk, Vec<(String, Secret)>, Refusal>,
        networkmanager: Arc<Mutex<OwnedUniqueName>>,
    ) -> Self {
        Self {
            asker,
            networkmanager,
            cancelled: broadcast::channel(CANCELS).0,
        }
    }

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
        let mut cancels = self.cancelled.subscribe();
        let key = (connection_path.to_string(), setting_name.clone());
        let asked = SecretAsk {
            connection: connection_ref(&connection),
            connection_path: key.0.clone(),
            setting: setting_name.clone(),
            rejected: flags & REQUEST_NEW != 0,
            fields,
        };
        // a call that is cancelled stops waiting, which withdraws the request
        let answer = tokio::select! {
            answer = self.asker.ask(asked) => answer,
            () = cancelled(&mut cancels, &key) => Err(NoAnswer::Refused(Refusal::AgentCanceled)),
        };
        let values = answer.map_err(|no_answer| match no_answer {
            NoAnswer::Refused(refusal) => AgentError::from(refusal),
            NoAnswer::Gone => restarting(),
        })?;
        Ok(HashMap::from([(setting_name, reply_setting(&values))]))
    }

    async fn cancel_get_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection_path: OwnedObjectPath,
        setting_name: String,
    ) -> Result<(), AgentError> {
        self.only_networkmanager(&header)?;
        // nobody waiting for it is no one to tell
        self.cancelled
            .send((connection_path.to_string(), setting_name))
            .unwrap_or_default();
        Ok(())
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

/// Resolves when the request for `key`, a connection path and a setting, is cancelled.
async fn cancelled(cancels: &mut broadcast::Receiver<(String, String)>, key: &(String, String)) {
    loop {
        match cancels.recv().await {
            Ok(cancelled) if cancelled == *key => return,
            Err(RecvError::Closed) => std::future::pending().await,
            Ok(_) | Err(RecvError::Lagged(_)) => {}
        }
    }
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
