//! The parts of Hyprland's JSON replies this crate reads, shaped as Hyprland 0.54 to 0.57 send
//! them. Missing fields take their defaults and unknown ones are ignored. Nothing here is public.

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::Error;

/// A window's address, the pointer Hyprland names it by in `j/clients`, in events and in
/// dispatchers. It is only valid while the window exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Address(pub(crate) u64);

impl Address {
    /// Reads `0x55d0c8f0`, as `j/clients` writes it, or `55d0c8f0`, as events do. `None` for
    /// anything else, an empty text included.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix("0x").unwrap_or(text);
        u64::from_str_radix(digits, 16).ok().map(Self)
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "0x{:x}", self.0)
    }
}

/// What a workspace is, whichever version describes it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Identity {
    /// A workspace with a number, `1` and up.
    Numbered(u32),
    /// A regular workspace with a name and no number, by its name.
    Named(String),
    /// A special workspace such as `special:scratch`.
    Special(String),
}

/// The workspace a window or monitor points at, and the head of a `j/workspaces` entry. 0.57 sends
/// `address`, `type` and an `id` only for numbered workspaces; 0.54 to 0.56 send `id` and `name`,
/// where named workspaces count down from -1337 and special ones are -99 to -2.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct WorkspaceRef {
    address: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<i64>,
    name: String,
}

impl WorkspaceRef {
    /// `None` for no workspace: a monitor without a special workspace shown, an unmapped window.
    pub(crate) fn identity(&self) -> Option<Identity> {
        identity(
            self.address.as_deref(),
            self.kind.as_deref(),
            self.id,
            &self.name,
        )
    }
}

fn identity(
    address: Option<&str>,
    kind: Option<&str>,
    id: Option<i64>,
    name: &str,
) -> Option<Identity> {
    let key = address
        .filter(|address| !address.is_empty())
        .unwrap_or(name);
    let number = id
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id > 0);
    let named = |key: &str| (!key.is_empty()).then(|| Identity::Named(key.to_owned()));
    let special = |key: &str| (!key.is_empty()).then(|| Identity::Special(key.to_owned()));
    match kind {
        Some("special") => special(key),
        Some("normal") => number.map(Identity::Numbered).or_else(|| named(key)),
        Some(_) => None,
        None => match id? {
            1.. => number.map(Identity::Numbered),
            -99..=-2 => special(name),
            ..=-1337 => named(name),
            _ => None,
        },
    }
}

/// An entry of `j/clients`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Client {
    pub(crate) address: String,
    pub(crate) mapped: bool,
    /// A background tab of a group.
    pub(crate) hidden: bool,
    pub(crate) at: [i32; 2],
    pub(crate) size: [i32; 2],
    pub(crate) workspace: WorkspaceRef,
    pub(crate) floating: bool,
    /// The id of its monitor, -1 for none.
    pub(crate) monitor: i64,
    pub(crate) class: String,
    pub(crate) title: String,
    /// The window's own fullscreen state: 0 none, bit 0 maximised, bit 1 fullscreen (0.54 and
    /// 0.55 can set both; 0.56 counts 1 and 2).
    pub(crate) fullscreen: i64,
    /// The addresses of the window's group, in tab order; empty without one.
    pub(crate) grouped: Vec<String>,
    /// 0 for the most recently focused window, -1 for one that never was.
    #[serde(rename = "focusHistoryID")]
    pub(crate) focus_history: i64,
    /// The window's `ext-foreign-toplevel-list` identifier, lowercase hexadecimal without padding.
    #[serde(rename = "stableId")]
    pub(crate) stable_id: String,
    /// The window's process; absent from a reply without it.
    pub(crate) pid: Option<i64>,
}

/// An entry of `j/workspaces`: regular and special workspaces alike.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct WorkspaceReply {
    address: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<i64>,
    pub(crate) name: String,
    /// The name of its monitor, `?` for none.
    pub(crate) monitor: String,
    /// The address of the window that had the focus last, `0x0` for none.
    pub(crate) lastwindow: String,
}

impl WorkspaceReply {
    pub(crate) fn identity(&self) -> Option<Identity> {
        identity(
            self.address.as_deref(),
            self.kind.as_deref(),
            self.id,
            &self.name,
        )
    }
}

/// An entry of `j/monitors`.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub(crate) struct Monitor {
    pub(crate) id: i64,
    pub(crate) name: String,
    /// The size in physical pixels, as the monitor is rotated.
    pub(crate) width: i32,
    pub(crate) height: i32,
    /// The position in the layout, in logical pixels.
    pub(crate) x: i32,
    pub(crate) y: i32,
    /// The space layer surfaces take: left, top, right, bottom, in logical pixels.
    pub(crate) reserved: [i32; 4],
    pub(crate) scale: f64,
    /// `wl_output.transform`: 0 normal, 1 to 3 rotated by 90° steps, 4 to 7 the same, flipped.
    pub(crate) transform: i32,
    pub(crate) focused: bool,
    pub(crate) disabled: bool,
    #[serde(rename = "activeWorkspace")]
    pub(crate) active_workspace: WorkspaceRef,
    #[serde(rename = "specialWorkspace")]
    pub(crate) special_workspace: WorkspaceRef,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            id: -1,
            name: String::new(),
            width: 0,
            height: 0,
            x: 0,
            y: 0,
            reserved: [0; 4],
            scale: 1.0,
            transform: 0,
            focused: false,
            disabled: false,
            active_workspace: WorkspaceRef::default(),
            special_workspace: WorkspaceRef::default(),
        }
    }
}

/// `j/version`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct VersionReply {
    pub(crate) version: String,
}

/// `j/devices`: only the keyboards are read.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct DevicesReply {
    pub(crate) keyboards: Vec<KeyboardReply>,
}

/// A keyboard of `j/devices`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct KeyboardReply {
    /// The codes of its layouts, comma separated (`us,de`); what `kb_layout` was, or what the
    /// device's own rules made.
    pub(crate) layout: String,
    /// The variants of its layouts, comma separated and in the same order (`,nodeadkeys`); empty
    /// or shorter than `layout` where a layout has none.
    pub(crate) variant: String,
    /// The description xkb gives the active layout (`English (US)`).
    pub(crate) active_keymap: String,
    /// Whether Hyprland takes it as the keyboard in use.
    pub(crate) main: bool,
}

/// `j/status`, which 0.55 and later answer.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct StatusReply {
    /// `lua` or `hyprlang`: which language configures Hyprland, and so which `dispatch` it takes.
    #[serde(rename = "configProvider")]
    pub(crate) config_provider: String,
}

/// `j/activewindow`: `{}` when no window has the focus.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ActiveWindowReply {
    pub(crate) address: String,
}

/// A Hyprland release: the two numbers the crate tells behaviour apart by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Version {
    pub(crate) major: u32,
    pub(crate) minor: u32,
}

impl Version {
    pub(crate) const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Reads `0.55.4` and anything that starts like it (`0.58.0-dev`); `None` otherwise.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('.').map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok()
        });
        Some(Self::new(numbers.next()??, numbers.next()??))
    }
}

/// Parses a reply. Hyprland writes a window's title as it is, so bytes that aren't UTF-8 are
/// replaced rather than failing the whole read.
pub(crate) fn parse<T: DeserializeOwned>(request: &'static str, reply: &[u8]) -> Result<T, Error> {
    serde_json::from_str(&String::from_utf8_lossy(reply))
        .map_err(|source| Error::Parse { request, source })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_of(json: &str) -> Option<Identity> {
        serde_json::from_str::<WorkspaceRef>(json)
            .unwrap()
            .identity()
    }

    #[test]
    fn an_address_is_hexadecimal_with_or_without_the_prefix() {
        assert_eq!(Address::parse("0x55d0c8f0"), Some(Address(0x55d0_c8f0)));
        assert_eq!(Address::parse("55D0c8f0"), Some(Address(0x55d0_c8f0)));
        assert_eq!(Address::parse(""), None);
        assert_eq!(Address::parse("0x"), None);
        assert_eq!(Address::parse("0xg1"), None);
        assert_eq!(Address(0x55d0_c8f0).to_string(), "0x55d0c8f0");
    }

    #[test]
    fn versions_are_read_by_their_first_two_numbers() {
        assert_eq!(Version::parse("0.55.4"), Some(Version::new(0, 55)));
        assert_eq!(Version::parse("0.58.0-dev"), Some(Version::new(0, 58)));
        assert_eq!(Version::parse("0.57"), Some(Version::new(0, 57)));
        assert_eq!(Version::parse("unknown"), None);
        assert_eq!(Version::parse(""), None);
        assert!(Version::new(0, 57) > Version::new(0, 54));
        assert!(Version::new(1, 0) > Version::new(0, 99));
    }

    #[test]
    fn workspaces_are_identified_the_same_in_every_version() {
        // 0.54 to 0.56
        assert_eq!(
            identity_of(r#"{"id": 3, "name": "3"}"#),
            Some(Identity::Numbered(3))
        );
        assert_eq!(
            identity_of(r#"{"id": -1337, "name": "web"}"#),
            Some(Identity::Named("web".into()))
        );
        assert_eq!(
            identity_of(r#"{"id": -98, "name": "special:scratch"}"#),
            Some(Identity::Special("special:scratch".into()))
        );
        assert_eq!(identity_of(r#"{"id": 0, "name": ""}"#), None);
        assert_eq!(identity_of(r#"{"id": -1, "name": ""}"#), None);
        // 0.57
        assert_eq!(
            identity_of(r#"{"address": "3", "id": 3, "type": "normal", "name": "3: mail"}"#),
            Some(Identity::Numbered(3))
        );
        assert_eq!(
            identity_of(r#"{"address": "web", "type": "normal", "name": "web"}"#),
            Some(Identity::Named("web".into()))
        );
        assert_eq!(
            identity_of(
                r#"{"address": "special:scratch", "type": "special", "name": "special:scratch"}"#
            ),
            Some(Identity::Special("special:scratch".into()))
        );
        assert_eq!(
            identity_of(r#"{"address": "", "type": "", "name": ""}"#),
            None
        );
    }

    #[test]
    fn a_client_without_the_fields_of_a_newer_version_takes_defaults() {
        let client: Client = serde_json::from_str(r#"{"address": "0x1", "mapped": true}"#).unwrap();
        assert_eq!(client.focus_history, 0);
        assert_eq!(client.stable_id, "");
        assert_eq!(client.grouped, Vec::<String>::new());
    }

    #[test]
    fn a_title_that_is_not_utf8_is_replaced_not_refused() {
        let reply = b"{\"address\": \"0x1\", \"title\": \"caf\xe9\"}";
        let client: Client = parse("j/clients", reply).unwrap();
        assert_eq!(client.title, "caf\u{fffd}");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_version_of_any_text_is_read_without_panicking(text in "\\PC{0,24}") {
            let _ = Version::parse(&text);
        }

        #[test]
        fn a_version_is_read_by_its_first_two_numbers(major: u32, minor: u32, patch: u32) {
            prop_assert_eq!(
                Version::parse(&format!("{major}.{minor}.{patch}-dev")),
                Some(Version::new(major, minor))
            );
        }
    }
}
