//! The authentication methods of a lock: what the administrator set up, and where it is written.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

/// The id of the method a lock has when `settings.toml` names none.
pub const DEFAULT_ID: &str = "password";

/// The PAM service of the default method, which the NixOS module installs.
pub const DEFAULT_SERVICE: &str = "atria-lock";

/// The most methods a lock has.
const MAX_METHODS: usize = 8;

/// The longest id, label and PAM service name, in characters.
const MAX_NAME: usize = 64;

/// One authentication method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodSpec {
    /// Its name, which `settings.toml` and the lock's `methods` use.
    pub id: String,
    /// What the user sees.
    pub label: String,
    /// Whether it runs without typed text (a fingerprint reader, a camera, a security key). The
    /// one method that isn't passive takes what is typed at the lock screen.
    pub passive: bool,
    /// The PAM service whose stack it asks.
    pub service: String,
}

impl MethodSpec {
    /// The typed method of a lock that sets up none: `password` on the PAM service `atria-lock`.
    #[must_use]
    pub fn password() -> Self {
        Self {
            id: DEFAULT_ID.to_owned(),
            label: "Password".to_owned(),
            passive: false,
            service: DEFAULT_SERVICE.to_owned(),
        }
    }
}

/// How long the methods wait and run. The defaults are what a shell has; tests set shorter ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How long a conversation may run before it is stopped.
    pub deadline: Duration,
    /// The least time between two starts of one passive method.
    pub gap: Duration,
    /// How long a passive method waits to start again after it was stopped: a fingerprint daemon
    /// frees its claim on the reader after the process that held it is gone.
    pub backoff: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(60),
            gap: Duration::from_secs(2),
            backoff: Duration::from_millis(1500),
        }
    }
}

/// `[atria.lock]` of `settings.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    methods: BTreeMap<String, Entry>,
}

/// One `[atria.lock.methods.<id>]`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Entry {
    label: Option<String>,
    passive: Option<bool>,
    pam_service: Option<String>,
}

/// The methods of the table `atria.lock` of `settings.toml`, or the default one for no table.
///
/// # Errors
///
/// What is wrong with the table, in a few words: an unknown key, an id or service that isn't a
/// name, more than eight methods, or a lock that doesn't have exactly one method that isn't
/// passive (the typed one: a lock with only passive methods could not be unlocked when they fail).
pub fn from_settings(lock: Option<&toml::Value>) -> Result<Vec<MethodSpec>, String> {
    let Some(lock) = lock else {
        return Ok(vec![MethodSpec::password()]);
    };
    let table: Table = lock
        .clone()
        .try_into()
        .map_err(|error: toml::de::Error| error.message().to_owned())?;
    if table.methods.len() > MAX_METHODS {
        return Err(format!("at most {MAX_METHODS} methods"));
    }
    let mut specs = Vec::with_capacity(table.methods.len());
    for (id, entry) in table.methods {
        if !is_name(&id) {
            return Err(format!(
                "`{id}` isn't a method id: lowercase letters, digits and `-`, at most {MAX_NAME}"
            ));
        }
        let service = entry.pam_service.unwrap_or_else(|| default_service(&id));
        if !is_service(&service) {
            return Err(format!(
                "`{service}` isn't a PAM service name: letters, digits, `-`, `_` and `.`, \
                 at most {MAX_NAME}"
            ));
        }
        let label = entry.label.unwrap_or_else(|| title(&id));
        if label.chars().count() > MAX_NAME || label.chars().any(char::is_control) {
            return Err(format!(
                "the label of `{id}` is one line of at most {MAX_NAME} characters"
            ));
        }
        specs.push(MethodSpec {
            id,
            label,
            passive: entry.passive.unwrap_or(false),
            service,
        });
    }
    match specs.iter().filter(|spec| !spec.passive).count() {
        1 => Ok(specs),
        typed => Err(format!(
            "a lock has exactly one method that isn't passive, and this has {typed}"
        )),
    }
}

/// `id` with a capital, the label of a method that names none.
fn title(id: &str) -> String {
    let mut characters = id.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default()
}

/// The service the NixOS module generates for a method: `atria-lock` for the default one and
/// `atria-lock-<id>` for the others.
fn default_service(id: &str) -> String {
    if id == DEFAULT_ID {
        DEFAULT_SERVICE.to_owned()
    } else {
        format!("{DEFAULT_SERVICE}-{id}")
    }
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_NAME
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_service(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_NAME
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Vec<MethodSpec>, String> {
        let value: toml::Value = toml::from_str(text).map_err(|error| error.to_string())?;
        from_settings(value.get("atria").and_then(|atria| atria.get("lock")))
    }

    #[test]
    fn no_table_is_one_typed_password_method() {
        assert_eq!(parse(""), Ok(vec![MethodSpec::password()]));
    }

    #[test]
    fn methods_are_read_with_their_defaults() {
        let specs = parse(
            r#"
[atria.lock.methods.password]
[atria.lock.methods.fingerprint]
label = "Fingerprint"
passive = true
[atria.lock.methods.face]
passive = true
pam-service = "howdy-lock"
"#,
        )
        .unwrap();
        let named = |id: &str| specs.iter().find(|spec| spec.id == id).unwrap().clone();
        assert_eq!(named("password"), MethodSpec::password());
        assert_eq!(
            named("fingerprint"),
            MethodSpec {
                id: "fingerprint".into(),
                label: "Fingerprint".into(),
                passive: true,
                service: "atria-lock-fingerprint".into(),
            }
        );
        assert_eq!(named("face").service, "howdy-lock");
        assert_eq!(named("face").label, "Face");
        assert_eq!(
            specs
                .iter()
                .map(|spec| spec.id.as_str())
                .collect::<Vec<_>>(),
            ["face", "fingerprint", "password"],
            "in the order of their ids"
        );
    }

    #[test]
    fn a_lock_needs_exactly_one_typed_method() {
        let only_passive = parse("[atria.lock.methods.fingerprint]\npassive = true\n").unwrap_err();
        assert!(only_passive.contains("exactly one"), "{only_passive}");
        let two = parse("[atria.lock.methods.a]\n[atria.lock.methods.b]\n").unwrap_err();
        assert!(two.contains("exactly one"), "{two}");
        assert!(parse("[atria.lock.methods]\n").is_err());
    }

    #[test]
    fn names_that_could_reach_beyond_a_service_are_refused() {
        for bad in ["../x", "a/b", "A", "", "a b"] {
            let text = format!("[atria.lock.methods.\"{bad}\"]\n");
            assert!(parse(&text).is_err(), "id {bad:?}");
        }
        for bad in ["/etc/pam.d/other", "a/b", "", "a b", "a\tb"] {
            let text = format!("[atria.lock.methods.password]\npam-service = {bad:?}\n");
            assert!(parse(&text).is_err(), "service {bad:?}");
        }
        assert!(parse("[atria.lock.methods.password]\nlabel = \"a\\nb\"\n").is_err());
    }

    #[test]
    fn unknown_keys_and_too_many_methods_are_refused() {
        assert!(parse("[atria.lock.methods.password]\nflavour = 1\n").is_err());
        assert!(parse("[atria.lock]\nflavour = 1\n").is_err());
        let tables: Vec<String> = (0..=MAX_METHODS)
            .map(|index| format!("[atria.lock.methods.m{index}]\npassive = {}\n", index > 0))
            .collect();
        let many = tables.concat();
        assert!(parse(&many).unwrap_err().contains("at most"));
    }

    #[test]
    fn the_limits_are_inclusive() {
        let tables: Vec<String> = (0..MAX_METHODS)
            .map(|index| format!("[atria.lock.methods.m{index}]\npassive = {}\n", index > 0))
            .collect();
        assert_eq!(
            parse(&tables.concat()).map(|specs| specs.len()),
            Ok(MAX_METHODS)
        );

        let label = "l".repeat(MAX_NAME);
        let ok = format!("[atria.lock.methods.password]\nlabel = \"{label}\"\n");
        assert!(parse(&ok).is_ok());
        let long = format!("[atria.lock.methods.password]\nlabel = \"{label}l\"\n");
        assert!(parse(&long).is_err());
    }

    #[test]
    fn ids_may_hold_digits_and_dashes() {
        assert!(
            parse("[atria.lock.methods.password]\n[atria.lock.methods.fp-2]\npassive = true\n")
                .is_ok()
        );
        assert!(!is_name("a_b"));
        assert!(is_service("howdy_lock.2-x"));
        assert!(!is_service("a/b"));
    }
}
