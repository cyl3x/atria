//! Reading property maps off the wire without building what a filter drops.
//!
//! Deserializing `a{sv}` into a map makes a `zvariant::Value` of every entry, and a byte array
//! costs about 64 bytes per byte that way. These seeds read the keys first and skip the values of
//! the ones nobody asked for, so a peer's large unwanted property costs the bytes it takes to
//! step over, and no memory.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use tracing::debug;
use zbus::zvariant::{DynamicType, OwnedVariant, Type};
use zbus::{Array, Dict, Message, OwnedObjectPath, Signature, Variant};

use crate::variant::{VARIANT, VARIANT_FIELDS};

/// A property map: name to value.
pub(crate) type Values = HashMap<String, OwnedVariant>;
/// An object's interfaces and their properties.
pub(crate) type Interfaces = HashMap<String, Values>;
/// An object manager's objects.
pub(crate) type Objects = HashMap<OwnedObjectPath, Interfaces>;

/// How much a mirror takes from a peer that is an app: the size of a message body, and the
/// shapes a kept value may have ([`Capped`]).
#[derive(Debug, Clone)]
pub(crate) struct Limit {
    bytes: usize,
    /// The peers already logged for an oversized body, so one that keeps sending them logs once.
    reported: Arc<Mutex<BTreeSet<String>>>,
}

/// The most peers remembered as logged; a peer that cycles names logs again after that.
const MAX_REPORTED: usize = 256;

impl Limit {
    pub(crate) fn new(bytes: usize) -> Self {
        Self {
            bytes,
            reported: Arc::default(),
        }
    }

    /// Whether `message`'s body is within the limit, logged at `debug` once per sender if not.
    pub(crate) fn admits(&self, message: &Message, what: &str) -> bool {
        let size = message.body().len();
        if size <= self.bytes {
            return true;
        }
        let sender = message
            .header()
            .sender()
            .map(ToString::to_string)
            .unwrap_or_default();
        let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
        if reported.len() >= MAX_REPORTED {
            reported.clear();
        }
        if reported.insert(sender.clone()) {
            debug!(%sender, size, limit = self.bytes, "{what} is over the body limit and is dropped");
        }
        false
    }
}

/// What a mirror keeps of an interface's properties.
#[derive(Debug, Clone, Default)]
pub(crate) struct Filters {
    /// Set for a mirror of apps' objects: bodies are limited and containers that amplify are not
    /// kept. `None` for the system daemons', which are trusted.
    pub(crate) limit: Option<Limit>,
    /// The properties kept of an interface; an interface without an entry keeps all.
    names: BTreeMap<&'static str, &'static [&'static str]>,
    /// The entries kept of a property that holds a dictionary, by interface and property.
    entries: BTreeMap<(&'static str, &'static str), &'static [&'static str]>,
}

impl Filters {
    pub(crate) fn keep(&mut self, interface: &'static str, names: &'static [&'static str]) {
        self.names.insert(interface, names);
    }

    pub(crate) fn keep_entries(
        &mut self,
        interface: &'static str,
        property: &'static str,
        keys: &'static [&'static str],
    ) {
        self.entries.insert((interface, property), keys);
    }

    /// The properties kept of `interface`; `None` keeps all.
    pub(crate) fn names(&self, interface: &str) -> Option<&'static [&'static str]> {
        self.names.get(interface).copied()
    }

    fn entries(&self, interface: &str, property: &str) -> Option<&'static [&'static str]> {
        self.entries.get(&(interface, property)).copied()
    }
}

/// What the mirror keeps: the interfaces an owner's object manager names, and the properties a
/// filter keeps of an interface.
#[derive(Debug, Clone, Default)]
pub(crate) struct Interests {
    pub(crate) filters: Filters,
    /// `None` keeps every interface.
    pub(crate) interfaces: Option<Vec<&'static str>>,
}

impl Interests {
    /// Whether the interface is kept at all.
    fn keeps(&self, interface: &str) -> bool {
        self.interfaces
            .as_ref()
            .is_none_or(|kept| kept.contains(&interface))
    }
}

/// A seed together with the signature it reads.
pub(crate) struct Shaped<S> {
    pub(crate) signature: Signature,
    pub(crate) seed: S,
}

impl<S> DynamicType for Shaped<S> {
    fn signature(&self) -> Signature {
        self.signature.clone()
    }
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for Shaped<S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.seed.deserialize(deserializer)
    }
}

/// An `a{sv}` of an interface's properties, of which the interface's filter keeps some.
pub(crate) struct Properties<'a> {
    pub(crate) filters: &'a Filters,
    pub(crate) interface: &'a str,
}

impl<'de> DeserializeSeed<'de> for Properties<'_> {
    type Value = Values;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Values, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Properties<'_> {
    type Value = Values;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a dictionary of variants")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Values, A::Error> {
        let names = self.filters.names(self.interface);
        let mut values = Values::new();
        while let Some(name) = map.next_key::<&str>()? {
            if !names.is_none_or(|names| names.contains(&name)) {
                map.next_value_seed(Skip)?;
            } else if let Some(keys) = self.filters.entries(self.interface, name) {
                let entries = Entries(keys, self.filters.limit.is_some());
                if let Some(value) = map.next_value_seed(entries)? {
                    values.insert(name.to_owned(), value);
                }
            } else if self.filters.limit.is_some() {
                if let Some(value) = map.next_value_seed(Capped)? {
                    values.insert(name.to_owned(), value);
                }
            } else {
                values.insert(name.to_owned(), map.next_value()?);
            }
        }
        Ok(values)
    }
}

/// A variant that holds a dictionary, of which only `keys` are kept: a dictionary of variants or
/// of strings. A variant of another type is dropped. The flag limits the entries' values as
/// [`Capped`] does.
struct Entries(&'static [&'static str], bool);

impl<'de> DeserializeSeed<'de> for Entries {
    type Value = Option<OwnedVariant>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_struct(VARIANT, VARIANT_FIELDS, self)
    }
}

impl<'de> Visitor<'de> for Entries {
    type Value = Option<OwnedVariant>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a variant")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let Some(signature) = seq.next_element::<Signature>()? else {
            return Ok(None);
        };
        if signature == *<HashMap<String, OwnedVariant>>::SIGNATURE {
            let Some(kept) = seq.next_element_seed(Keys(self.0, self.1))? else {
                return Ok(None);
            };
            Ok(OwnedVariant::try_from(Variant::from(Dict::from(kept))).ok())
        } else if signature == *<HashMap<String, String>>::SIGNATURE {
            let Some(mut all) = seq.next_element::<HashMap<String, String>>()? else {
                return Ok(None);
            };
            all.retain(|key, _| self.0.contains(&key.as_str()));
            Ok(OwnedVariant::try_from(Variant::from(Dict::from(all))).ok())
        } else {
            seq.next_element::<IgnoredAny>()?;
            Ok(None)
        }
    }
}

/// An `a{sv}` of which only the entries named `keys` are kept; the flag limits their values as
/// [`Capped`] does.
struct Keys(&'static [&'static str], bool);

impl<'de> DeserializeSeed<'de> for Keys {
    type Value = Values;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Values, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Keys {
    type Value = Values;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a dictionary of variants")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Values, A::Error> {
        let mut values = Values::new();
        while let Some(key) = map.next_key::<&str>()? {
            if !self.0.contains(&key) {
                map.next_value_seed(Skip)?;
            } else if self.1 {
                if let Some(value) = map.next_value_seed(Capped)? {
                    values.insert(key.to_owned(), value);
                }
            } else {
                values.insert(key.to_owned(), map.next_value()?);
            }
        }
        Ok(values)
    }
}

/// A variant of a scalar type or a string array, which a mirror with a [`Limit`] keeps: every
/// element of another container becomes a `Value`, about 64 bytes per byte of a byte array, so
/// those are stepped over (`None`).
pub(crate) struct Capped;

impl<'de> DeserializeSeed<'de> for Capped {
    type Value = Option<OwnedVariant>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_struct(VARIANT, VARIANT_FIELDS, self)
    }
}

impl<'de> Visitor<'de> for Capped {
    type Value = Option<OwnedVariant>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a variant")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let Some(signature) = seq.next_element::<Signature>()? else {
            return Ok(None);
        };
        // a value is decoded by its type, as only these shapes are kept: zvariant's own reading of a
        // variant's content is private
        macro_rules! keep {
            ($type:ty) => {
                seq.next_element::<$type>()?
                    .and_then(|value| OwnedVariant::try_from(Variant::from(value)).ok())
            };
        }
        let kept = match signature.to_string().as_str() {
            "y" => keep!(u8),
            "b" => keep!(bool),
            "n" => keep!(i16),
            "q" => keep!(u16),
            "i" => keep!(i32),
            "u" => keep!(u32),
            "x" => keep!(i64),
            "t" => keep!(u64),
            "d" => keep!(f64),
            "s" => keep!(String),
            "o" => seq
                .next_element::<OwnedObjectPath>()?
                .and_then(|value| OwnedVariant::try_from(Variant::from(value.into_inner())).ok()),
            "g" => keep!(Signature),
            "as" => seq
                .next_element::<Vec<String>>()?
                .and_then(|value| OwnedVariant::try_from(Variant::from(Array::from(value))).ok()),
            _ => {
                seq.next_element::<IgnoredAny>()?;
                None
            }
        };
        Ok(kept)
    }
}

/// A variant whose value is stepped over.
struct Skip;

impl<'de> DeserializeSeed<'de> for Skip {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_struct(VARIANT, VARIANT_FIELDS, self)
    }
}

impl<'de> Visitor<'de> for Skip {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a variant")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let Some(signature) = seq.next_element::<Signature>()? else {
            return Ok(());
        };
        // a byte array is borrowed from the message whole, instead of stepped over by element
        if signature == *<Vec<u8>>::SIGNATURE {
            seq.next_element::<&[u8]>()?;
        } else {
            seq.next_element::<IgnoredAny>()?;
        }
        Ok(())
    }
}

/// The arguments of `PropertiesChanged`: the interface, the changed values the interface's filter
/// keeps, and the invalidated names it keeps.
pub(crate) struct Changed<'a>(pub(crate) &'a Filters);

impl<'de> DeserializeSeed<'de> for Changed<'_> {
    type Value = (String, Values, Vec<String>);

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_tuple(3, self)
    }
}

impl<'de> Visitor<'de> for Changed<'_> {
    type Value = (String, Values, Vec<String>);

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the arguments of PropertiesChanged")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let interface: String = seq
            .next_element()?
            .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
        let names = self.0.names(interface.as_str());
        let values = seq
            .next_element_seed(Properties {
                filters: self.0,
                interface: &interface,
            })?
            .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
        let invalidated = seq
            .next_element_seed(Names(names))?
            .ok_or_else(|| serde::de::Error::invalid_length(2, &self))?;
        Ok((interface, values, invalidated))
    }
}

/// An `as` of which only `names` are kept; all of them for `None`.
struct Names(Option<&'static [&'static str]>);

impl<'de> DeserializeSeed<'de> for Names {
    type Value = Vec<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Names {
    type Value = Vec<String>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of names")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut kept = Vec::new();
        while let Some(name) = seq.next_element::<&str>()? {
            if self.0.is_none_or(|names| names.contains(&name)) {
                kept.push(name.to_owned());
            }
        }
        Ok(kept)
    }
}

/// An `a{sa{sv}}`: the interfaces the mirror keeps, with the properties it keeps of each.
pub(crate) struct Kept<'a>(pub(crate) &'a Interests);

impl<'de> DeserializeSeed<'de> for Kept<'_> {
    type Value = Interfaces;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Kept<'_> {
    type Value = Interfaces;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a dictionary of interfaces")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut interfaces = Interfaces::new();
        while let Some(interface) = map.next_key::<&str>()? {
            if self.0.keeps(interface) {
                let properties = Properties {
                    filters: &self.0.filters,
                    interface,
                };
                interfaces.insert(interface.to_owned(), map.next_value_seed(properties)?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(interfaces)
    }
}

/// The arguments of `InterfacesAdded`: the path and the interfaces the mirror keeps.
pub(crate) struct Added<'a>(pub(crate) &'a Interests);

impl<'de> DeserializeSeed<'de> for Added<'_> {
    type Value = (OwnedObjectPath, Interfaces);

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_tuple(2, self)
    }
}

impl<'de> Visitor<'de> for Added<'_> {
    type Value = (OwnedObjectPath, Interfaces);

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the arguments of InterfacesAdded")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let path = seq
            .next_element()?
            .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
        let interfaces = seq
            .next_element_seed(Kept(self.0))?
            .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
        Ok((path, interfaces))
    }
}

/// `GetManagedObjects`'s reply: an `a{oa{sa{sv}}}` of the interfaces the mirror keeps.
pub(crate) struct Listing<'a>(pub(crate) &'a Interests);

impl<'de> DeserializeSeed<'de> for Listing<'_> {
    type Value = Objects;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Listing<'_> {
    type Value = Objects;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a dictionary of objects")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut objects = Objects::new();
        while let Some(path) = map.next_key::<OwnedObjectPath>()? {
            objects.insert(path, map.next_value_seed(Kept(self.0))?);
        }
        Ok(objects)
    }
}

#[cfg(test)]
mod counting {
    //! An allocator that counts what the current thread allocates, to measure what a read costs.

    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCATED: Cell<usize> = const { Cell::new(0) };
    }

    struct Counting;

    #[global_allocator]
    static COUNTING: Counting = Counting;

    // SAFETY: every method forwards to the system allocator with the same arguments; the count is
    // a thread-local cell that allocates nothing.
    #[expect(unsafe_code, reason = "a counting allocator for the tests")]
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // the thread is shutting down when the cell is gone, and nothing is counted then
            match ALLOCATED.try_with(|bytes| bytes.set(bytes.get().saturating_add(layout.size()))) {
                Ok(()) | Err(_) => {}
            }
            // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract, which is passed on
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract, which is passed on
            unsafe { System.dealloc(pointer, layout) }
        }
    }

    /// The bytes `work` allocates on this thread, and what it returns.
    pub(super) fn allocated<T>(work: impl FnOnce() -> T) -> (usize, T) {
        let before = ALLOCATED.with(Cell::get);
        let value = work();
        (ALLOCATED.with(Cell::get) - before, value)
    }
}

#[cfg(test)]
mod tests {
    use serde::ser::{Serialize, SerializeMap, Serializer};
    use zbus::wire::serialized::{Context, Data};
    use zbus::wire::{LE, to_bytes};
    use zbus::zvariant::as_value;

    use super::counting::allocated;
    use super::*;

    const MIB: usize = 1024 * 1024;

    /// An `a{sv}` of a byte array of `size` bytes named `Big` and a number named `Wanted`.
    struct Mixed {
        size: usize,
    }

    impl Type for Mixed {
        const SIGNATURE: &'static Signature = &Signature::Dict {
            key: zbus::wire::signature::Child::Static {
                child: &Signature::Str,
            },
            value: zbus::wire::signature::Child::Static {
                child: &Signature::Variant,
            },
        };
    }

    impl Serialize for Mixed {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(2))?;
            map.serialize_entry("Big", &as_value::Serialize(&vec![7_u8; self.size]))?;
            map.serialize_entry("Wanted", &as_value::Serialize(&42_u32))?;
            map.end()
        }
    }

    fn wire<T: Type + Serialize>(value: &T) -> Data<'static, 'static> {
        to_bytes(Context::new(LE, 0), value).unwrap()
    }

    #[test]
    fn the_counter_sees_what_a_value_per_byte_costs() {
        let data = wire(&Mixed { size: 64 * 1024 });
        let (bytes, values) = allocated(|| {
            data.deserialize::<HashMap<String, OwnedVariant>>()
                .unwrap()
                .0
        });
        assert_eq!(values.len(), 2);
        assert!(bytes > 64 * 64 * 1024, "{bytes} bytes");
    }

    #[test]
    fn a_large_unwanted_array_costs_no_more_than_a_small_bound() {
        let mut filters = Filters::default();
        filters.keep("i", &["Wanted"]);
        let data = wire(&Mixed { size: 8 * MIB });
        let (bytes, values) = allocated(|| {
            data.deserialize_with_seed(Shaped {
                signature: Mixed::SIGNATURE.clone(),
                seed: Properties {
                    filters: &filters,
                    interface: "i",
                },
            })
            .unwrap()
            .0
        });
        assert_eq!(values.keys().collect::<Vec<_>>(), ["Wanted"]);
        assert_eq!(
            u32::try_from(values["Wanted"].try_clone().unwrap()).ok(),
            Some(42)
        );
        assert!(bytes < 16 * 1024, "{bytes} bytes");
    }

    /// An `a{sv}` with a `Metadata` that is a dictionary of `size` bytes and a number, and a
    /// `Strings` that is a dictionary of strings.
    struct Properties2 {
        size: usize,
    }

    impl Type for Properties2 {
        const SIGNATURE: &'static Signature = <Mixed as Type>::SIGNATURE;
    }

    impl Serialize for Properties2 {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(3))?;
            map.serialize_entry("Metadata", &as_value::Serialize(&Mixed { size: self.size }))?;
            map.serialize_entry(
                "Strings",
                &as_value::Serialize(&HashMap::from([("Wanted", "yes"), ("Other", "no")])),
            )?;
            map.serialize_entry("Number", &as_value::Serialize(&1_u32))?;
            map.end()
        }
    }

    #[test]
    fn a_property_that_holds_a_dictionary_keeps_the_entries_that_are_named() {
        let mut filters = Filters::default();
        filters.keep_entries("i", "Metadata", &["Wanted"]);
        filters.keep_entries("i", "Strings", &["Wanted"]);
        let data = wire(&Properties2 { size: 8 * MIB });
        let signature = Properties2::SIGNATURE.clone();
        let (bytes, values) = allocated(|| {
            data.deserialize_with_seed(Shaped {
                signature,
                seed: Properties {
                    filters: &filters,
                    interface: "i",
                },
            })
            .unwrap()
            .0
        });
        assert!(bytes < 16 * 1024, "{bytes} bytes");
        assert_eq!(values.len(), 3);
        let metadata: HashMap<String, OwnedVariant> =
            values["Metadata"].try_clone().unwrap().try_into().unwrap();
        assert_eq!(metadata.keys().collect::<Vec<_>>(), ["Wanted"]);
        let strings: HashMap<String, String> =
            values["Strings"].try_clone().unwrap().try_into().unwrap();
        assert_eq!(
            strings,
            HashMap::from([("Wanted".to_owned(), "yes".to_owned())])
        );
    }

    #[test]
    fn without_a_filter_every_property_is_kept() {
        let data = wire(&Mixed { size: 16 });
        let values = data
            .deserialize_with_seed(Shaped {
                signature: Mixed::SIGNATURE.clone(),
                seed: Properties {
                    filters: &Filters::default(),
                    interface: "i",
                },
            })
            .unwrap()
            .0;
        assert_eq!(values.len(), 2);
    }

    #[test]
    fn a_property_change_keeps_what_the_interface_filter_names_of_values_and_invalidations() {
        let mut filters = Filters::default();
        filters.keep("a.B", &["Wanted", "Stale"]);
        let read = |interface: &str| {
            let data = wire(&(
                interface,
                Mixed { size: 8 * MIB },
                vec!["Big", "Stale", "Other"],
            ));
            let signature = <(&str, Mixed, Vec<&str>)>::SIGNATURE.clone();
            let (bytes, (interface, values, invalidated)) = allocated(|| {
                data.deserialize_with_seed(Shaped {
                    signature,
                    seed: Changed(&filters),
                })
                .unwrap()
                .0
            });
            (bytes, interface, values.len(), invalidated)
        };

        let (bytes, interface, values, invalidated) = read("a.B");
        assert_eq!(
            (interface.as_str(), values, invalidated),
            ("a.B", 1, vec!["Stale".to_owned()])
        );
        assert!(bytes < 16 * 1024, "{bytes} bytes");
        let (_bytes, _interface, values, invalidated) = read("c.D");
        assert_eq!(
            (values, invalidated.len()),
            (2, 3),
            "an interface without a filter keeps all"
        );
    }

    #[test]
    fn an_object_managers_listing_drops_the_interfaces_nobody_keeps_and_filters_the_rest() {
        struct Listed(usize);

        impl Type for Listed {
            const SIGNATURE: &'static Signature = &Signature::Dict {
                key: zbus::wire::signature::Child::Static {
                    child: &Signature::ObjectPath,
                },
                value: zbus::wire::signature::Child::Static {
                    child: &Signature::Dict {
                        key: zbus::wire::signature::Child::Static {
                            child: &Signature::Str,
                        },
                        value: zbus::wire::signature::Child::Static {
                            child: <Mixed as Type>::SIGNATURE,
                        },
                    },
                },
            };
        }

        impl Serialize for Listed {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(Some(1))?;
                let interfaces = BTreeMap::from([
                    ("kept.One", Mixed { size: self.0 }),
                    ("dropped.Two", Mixed { size: self.0 }),
                ]);
                map.serialize_entry(
                    &zbus::ObjectPath::from_static_str_unchecked("/a"),
                    &interfaces,
                )?;
                map.end()
            }
        }

        let interests = Interests {
            filters: {
                let mut filters = Filters::default();
                filters.keep("kept.One", &["Wanted"]);
                filters
            },
            interfaces: Some(vec!["kept.One"]),
        };
        let data = wire(&Listed(8 * MIB));
        let (bytes, objects) = allocated(|| {
            data.deserialize_with_seed(Shaped {
                signature: Listed::SIGNATURE.clone(),
                seed: Listing(&interests),
            })
            .unwrap()
            .0
        });
        let interfaces = objects.values().next().unwrap();
        assert_eq!(interfaces.keys().collect::<Vec<_>>(), ["kept.One"]);
        assert_eq!(interfaces["kept.One"].len(), 1);
        assert!(bytes < 16 * 1024, "{bytes} bytes");
    }

    /// An `a{sv}` of `Identity`, an `av` of `count` bytes as variants, and a number `Wanted`.
    struct Amplified {
        count: usize,
    }

    impl Type for Amplified {
        const SIGNATURE: &'static Signature = <Mixed as Type>::SIGNATURE;
    }

    impl Serialize for Amplified {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(Some(2))?;
            let items: Vec<Variant<'_>> = (0..self.count).map(|_| 7_u8.into()).collect();
            map.serialize_entry("Identity", &as_value::Serialize(&items))?;
            map.serialize_entry("Wanted", &as_value::Serialize(&42_u32))?;
            map.end()
        }
    }

    fn capped() -> Filters {
        Filters {
            limit: Some(Limit::new(MIB)),
            ..Filters::default()
        }
    }

    fn read_with(filters: &Filters, data: &Data<'static, 'static>) -> Values {
        data.deserialize_with_seed(Shaped {
            signature: Mixed::SIGNATURE.clone(),
            seed: Properties {
                filters,
                interface: "i",
            },
        })
        .unwrap()
        .0
    }

    #[test]
    fn a_capped_mirror_steps_over_a_container_of_variants_within_a_small_bound() {
        let data = wire(&Amplified { count: 200 * 1024 });
        assert!(data.bytes().len() < MIB, "the body is within the limit");
        let (bytes, values) = allocated(|| read_with(&capped(), &data));
        assert_eq!(values.keys().collect::<Vec<_>>(), ["Wanted"]);
        assert!(bytes < 2 * MIB, "{bytes} bytes");
    }

    #[test]
    fn an_uncapped_mirror_still_keeps_a_large_byte_array() {
        let data = wire(&Mixed { size: MIB });
        let values = read_with(&Filters::default(), &data);
        assert_eq!(values.len(), 2);
        let big: Vec<u8> = values["Big"].try_clone().unwrap().try_into().unwrap();
        assert_eq!(big.len(), MIB);
    }

    #[test]
    fn a_capped_mirror_keeps_scalars_and_string_arrays() {
        struct Kinds;

        impl Type for Kinds {
            const SIGNATURE: &'static Signature = <Mixed as Type>::SIGNATURE;
        }

        impl Serialize for Kinds {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("Name", &as_value::Serialize(&"x"))?;
                map.serialize_entry("Names", &as_value::Serialize(&vec!["a", "b"]))?;
                map.serialize_entry("Blob", &as_value::Serialize(&vec![1_u8, 2]))?;
                map.end()
            }
        }

        let data = wire(&Kinds);
        let values = read_with(&capped(), &data);
        let mut names: Vec<_> = values.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["Name", "Names"]);
    }
}
