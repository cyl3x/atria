//! [`Secret`]: a password, passphrase or PIN that wipes its memory when dropped.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// A password, passphrase or PIN the user typed. Its memory is overwritten when it is dropped, its
/// `Debug` doesn't show it so it can't reach a log, and it has no `Display` and no `Deref`.
///
/// It protects the copies this type owns, and nothing else: a copy made through [`expose`](Self::expose)
/// (a `String`, a line written to a socket) is the caller's to wipe, and copies held elsewhere
/// (a UI toolkit's text input, the kernel's socket buffers, PAM, greetd, gpg-agent) are out of
/// reach. A secret never enters a state or a log.
///
/// It serialises as a plain string, for the sockets that carry one. Deserializing copies the text
/// into a wiped buffer, but a deserializer's own scratch buffer for an escaped string (`serde_json`
/// builds one) isn't wiped.
///
/// Equality compares the text and isn't constant-time: it exists for the commands and outcomes that
/// derive `PartialEq`, not for checking a password.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// The secret's text. Whatever it is copied into isn't wiped.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the secret has no text.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for Secret {
    /// Takes ownership of `text`, whose buffer is wiped when the secret drops.
    fn from(text: String) -> Self {
        Self(Zeroizing::new(text))
    }
}

impl From<&str> for Secret {
    /// Copies `text`; the caller's copy stays the caller's to wipe.
    fn from(text: &str) -> Self {
        Self(Zeroizing::new(text.to_owned()))
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // a borrowed string is copied once; an owned one (an escaped string) is taken as it is
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = Secret;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Secret, E> {
                Ok(Secret::from(text))
            }

            fn visit_string<E: serde::de::Error>(self, text: String) -> Result<Secret, E> {
                Ok(Secret::from(text))
            }
        }

        deserializer.deserialize_string(Visitor)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn debug_is_redacted() {
        assert_eq!(
            format!("{:?}", Secret::from("hunter2")),
            "Secret(<redacted>)"
        );
    }

    #[test]
    fn it_round_trips_as_a_json_string() {
        let line = serde_json::to_string(&Secret::from("hunter2")).unwrap();
        assert_eq!(line, r#""hunter2""#);
        let back: Secret = serde_json::from_str(&line).unwrap();
        assert_eq!(back.expose(), "hunter2");
    }

    #[test]
    fn an_escaped_string_deserializes_correctly() {
        let back: Secret = serde_json::from_str(r#""a\"b\\c\ndé😀""#).unwrap();
        assert_eq!(back.expose(), "a\"b\\c\ndé😀");
        assert_eq!(serde_json::to_value(&back).unwrap(), json!("a\"b\\c\ndé😀"));
    }

    #[test]
    fn something_that_is_no_string_is_refused() {
        let error = serde_json::from_str::<Secret>("5").unwrap_err();
        assert!(error.to_string().contains("expected a string"), "{error}");
    }

    #[test]
    fn is_empty_and_clone() {
        assert!(Secret::from(String::new()).is_empty());
        let secret = Secret::from("x".to_owned());
        assert!(!secret.is_empty());
        assert_eq!(secret.clone().expose(), "x");
    }
}
