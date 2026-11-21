//! Reading D-Bus variants leniently: a value of another type than expected counts as missing
//! rather than failing the whole message. Applications get property types wrong now and then, and
//! one wrong property shouldn't hide an item.

use std::fmt;
use std::marker::PhantomData;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, SeqAccess, Visitor};
use zbus::{Signature, Type};

/// How zbus presents a variant to serde: a structure of its signature and its value. Every reader
/// that steps into a variant by hand relies on it.
pub const VARIANT: &str = "Variant";
/// The fields of that structure, in order.
pub const VARIANT_FIELDS: &[&str] = &["signature", "value"];

/// A variant read as `T`, or `None` when it holds another type: the value of a `v`, such as
/// `Properties.Get`'s reply or a child in a dbusmenu layout.
#[derive(Debug)]
pub struct Lenient<T>(pub Option<T>);

impl<T> Type for Lenient<T> {
    const SIGNATURE: &'static Signature = &Signature::Variant;
}

impl<'de, T: Deserialize<'de> + Type> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_struct(VARIANT, VARIANT_FIELDS, LenientVisitor(PhantomData))
            .map(Lenient)
    }
}

/// Reads a dictionary entry's variant as `T`, or as `None` when it holds another type: for
/// `#[serde(deserialize_with)]` on the fields of an `a{sv}` read into a struct.
///
/// # Errors
///
/// When the data isn't a variant at all.
pub fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Type,
{
    Lenient::deserialize(deserializer).map(|lenient| lenient.0)
}

struct LenientVisitor<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de> + Type> Visitor<'de> for LenientVisitor<T> {
    type Value = Option<T>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "a variant holding {}", T::SIGNATURE)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let signature: Signature = seq
            .next_element()?
            .ok_or_else(|| de::Error::invalid_length(0, &self))?;
        if signature == *T::SIGNATURE {
            seq.next_element()
        } else {
            seq.next_element::<IgnoredAny>()?;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zbus::Variant as Value;
    use zbus::wire::{LE, serialized::Context, to_bytes};

    use super::*;

    fn wire<T: serde::Serialize + Type>(
        value: &T,
    ) -> zbus::wire::serialized::Data<'static, 'static> {
        let context = Context::new(LE, 0);
        to_bytes(context, value).unwrap()
    }

    #[test]
    fn a_variant_of_the_wrong_type_is_missing_and_the_rest_is_read() {
        let entries: HashMap<&str, Value<'_>> =
            HashMap::from([("count", Value::from("many")), ("label", Value::from("x"))]);
        let data = wire(&entries);
        let (read, _) = data.deserialize::<HashMap<String, Lenient<u32>>>().unwrap();
        assert!(
            read["count"].0.is_none(),
            "a string where a number is expected"
        );
        let (strings, _) = data
            .deserialize::<HashMap<String, Lenient<String>>>()
            .unwrap();
        assert_eq!(strings["count"].0.as_deref(), Some("many"));
        assert_eq!(strings["label"].0.as_deref(), Some("x"));
    }
}
