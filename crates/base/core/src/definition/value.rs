//! [`Value`], what a property, a callback's argument or an answer holds as plain data, and
//! [`ArgumentError`], why a call's arguments don't parse.

use std::borrow::Cow;
use std::error::Error as StdError;
use std::fmt;
use std::hash::{Hash, Hasher};

use super::Color;
use crate::Picture;

/// A value of a global's property, of a callback's argument, or of an answer, without naming the
/// toolkit: the runtime converts it to and from its own. UI thread only, as an image is.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A `bool`.
    Bool(bool),
    /// A `float`, an `int`, a `duration` (milliseconds) or a `length`.
    Number(f64),
    /// A `string`.
    String(String),
    /// An array, `[T]`.
    List(Vec<Value>),
    /// A `struct`: every field the library declares, in any order. A field left out is an error
    /// in a list's rows, so an absent optional is a record of defaults.
    Struct(Vec<(Cow<'static, str>, Value)>),
    /// A value of a library `enum`.
    Enum {
        /// The enumeration's name, such as `NetworkBand`.
        name: Cow<'static, str>,
        /// The variant's name as declared, such as `ghz-5`.
        variant: Cow<'static, str>,
    },
    /// An `image`, from pixels a service decoded; `None` is the empty image. A property's value,
    /// a struct's field or an answer; a callback never receives one.
    Image(Option<Picture>),
    /// A `color`.
    Color(Color),
}

/// Equal values hash the same, `0.0` and `-0.0` alike, so a runtime finds an argument set by its
/// hash.
impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash_into(state);
    }
}

impl Value {
    /// A struct from its fields.
    pub fn record<const N: usize>(fields: [(&'static str, Value); N]) -> Self {
        Self::Struct(
            fields
                .into_iter()
                .map(|(name, value)| (Cow::Borrowed(name), value))
                .collect(),
        )
    }

    /// A value of the enumeration `name`.
    pub fn variant(name: &'static str, variant: &'static str) -> Self {
        Self::Enum {
            name: Cow::Borrowed(name),
            variant: Cow::Borrowed(variant),
        }
    }

    /// The `bool`, if this is one.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// The number, if this is one.
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            _ => None,
        }
    }

    /// The text, if this is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    /// The items, if this is a list.
    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    /// The field `name`, if this is a struct that has it.
    pub fn field(&self, name: &str) -> Option<&Value> {
        match self {
            Self::Struct(fields) => fields
                .iter()
                .find_map(|(field, value)| (field == name).then_some(value)),
            _ => None,
        }
    }

    /// Feeds the value to `state`, so that equal values feed the same: `0.0` and `-0.0` alike.
    pub(crate) fn hash_into(&self, mut state: &mut dyn Hasher) {
        match self {
            Self::Bool(value) => {
                state.write_u8(0);
                value.hash(&mut state);
            }
            Self::Number(number) => {
                state.write_u8(1);
                hash_number(*number, state);
            }
            Self::String(text) => {
                state.write_u8(2);
                text.hash(&mut state);
            }
            Self::List(items) => {
                state.write_u8(3);
                state.write_usize(items.len());
                for item in items {
                    item.hash_into(state);
                }
            }
            Self::Struct(fields) => {
                state.write_u8(4);
                for (name, value) in fields {
                    name.hash(&mut state);
                    value.hash_into(state);
                }
            }
            Self::Enum { name, variant } => {
                state.write_u8(5);
                name.hash(&mut state);
                variant.hash(&mut state);
            }
            Self::Image(_) => state.write_u8(6),
            Self::Color(color) => {
                state.write_u8(7);
                color.hash(&mut state);
            }
        }
    }

    /// What kind of value this is, with its article (`a number`): what a message may say of a
    /// value that might be a passphrase.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bool(_) => "a bool",
            Self::Number(number) if !number.is_finite() => "a number that isn't finite",
            Self::Number(_) => "a number",
            Self::String(_) => "a string",
            Self::List(_) => "a list",
            Self::Struct(_) => "a struct",
            Self::Enum { .. } => "an enum value",
            Self::Image(_) => "an image",
            Self::Color(_) => "a color",
        }
    }
}

/// Feeds `number` to `state` so that equal numbers feed the same: `-0.0` as `0.0`.
pub(crate) fn hash_number(number: f64, state: &mut dyn Hasher) {
    state.write_u64((number + 0.0).to_bits());
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

/// Why the arguments of a call to a callback don't parse. It names the callback, the argument
/// and the types, never the value: an argument may be a passphrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgumentError {
    /// The call has another number of arguments than the callback declares.
    Arity {
        /// The callback, as Slint names it.
        callback: &'static str,
        /// How many it declares.
        expected: usize,
        /// How many came.
        got: usize,
    },
    /// An argument isn't a value of the declared type: another kind, or one the type can't hold.
    Type {
        /// The callback, as Slint names it.
        callback: &'static str,
        /// The argument's place, from 1.
        position: usize,
        /// The argument's name.
        argument: &'static str,
        /// The Slint type it declares.
        expected: Cow<'static, str>,
        /// What came instead ([`Value::kind`]).
        got: &'static str,
    },
}

impl fmt::Display for ArgumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Arity {
                callback,
                expected,
                got,
            } => {
                let plural = if *expected == 1 { "" } else { "s" };
                write!(
                    f,
                    "`{callback}` takes {expected} argument{plural}, not {got}"
                )
            }
            Self::Type {
                callback,
                position,
                argument,
                expected,
                got,
            } => write!(
                f,
                "`{callback}` argument {position} (`{argument}`) is {got}, not a valid `{expected}`"
            ),
        }
    }
}

impl StdError for ArgumentError {}
