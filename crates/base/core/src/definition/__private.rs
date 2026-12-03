//! What the derives' generated code calls. Not for use elsewhere: it follows the derives, not a
//! stable interface.

pub use std::borrow::Cow;
pub use std::time::Duration;

use super::AttemptTarget;
pub use super::slint::{begin, enum_variant, struct_field};
use super::{ArgumentError, Shape, Value};

/// Checks that `T` can name an attempt's target, at the field's own span.
pub const fn target<T: AttemptTarget>() {}

/// Whether `a` and `b` are the same text, which `==` isn't in a `const fn`.
const fn same(a: &str, b: &str) -> bool {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    while let ([first, rest @ ..], [other, rest_of_b @ ..]) = (a, b) {
        if *first != *other {
            return false;
        }
        (a, b) = (rest, rest_of_b);
    }
    a.is_empty() && b.is_empty()
}

/// The positions among `own`, an action's argument names, of the `wanted` names: the target of an
/// action that reports through another's attempt. A name the action lacks is a compile error,
/// at the action's `reports = …`.
#[expect(
    clippy::indexing_slicing,
    reason = "a const fn has no `get`; the assert is the compile error"
)]
pub const fn feed_target<const N: usize>(wanted: &[&str], own: &[&str]) -> [usize; N] {
    let mut found = [0; N];
    let mut at = 0;
    while at < N {
        let mut position = 0;
        loop {
            assert!(
                position < own.len(),
                "an action that `reports = …` has a field of each name the other action's \
                 `target` names"
            );
            if same(wanted[at], own[position]) {
                found[at] = position;
                break;
            }
            position += 1;
        }
        at += 1;
    }
    found
}

/// The error of a call with `got` arguments to `callback`, which takes `expected`.
pub fn arity(callback: &'static str, expected: usize, got: usize) -> ArgumentError {
    ArgumentError::Arity {
        callback,
        expected,
        got,
    }
}

/// The argument at `position` (from 1) of a call to `callback`, called `name`, as a `T`.
///
/// # Errors
///
/// When the value isn't a `T`.
pub fn argument<T: Shape>(
    callback: &'static str,
    position: usize,
    name: &'static str,
    value: &Value,
) -> Result<T, ArgumentError> {
    T::from_value(value).ok_or_else(|| ArgumentError::Type {
        callback,
        position,
        argument: name,
        expected: T::slint_type(),
        got: value.kind(),
    })
}

/// The value of an `Option` field: its value, or the default of its type, which a config shows
/// while `has-…` is false.
pub fn optional<T: Shape + Default>(value: Option<&T>) -> Value {
    match value {
        Some(value) => value.to_value(),
        None => T::default().to_value(),
    }
}

/// The Slint name of the row field `field` that keys a list, `fallback` when the row's shape
/// doesn't say.
pub fn key<T: Shape>(field: &str, fallback: &'static str) -> &'static str {
    T::slint_field(field).unwrap_or(fallback)
}

/// The smaller of `a` and `b`, `a` when they are equal or can't be ordered.
pub fn join_min<T: PartialOrd>(a: T, b: T) -> T {
    if b < a { b } else { a }
}

/// The larger of `a` and `b`, `a` when they are equal or can't be ordered.
pub fn join_max<T: PartialOrd>(a: T, b: T) -> T {
    if b > a { b } else { a }
}

/// A parameter `#[join(union)]` takes: a list.
#[diagnostic::on_unimplemented(
    message = "`#[join(union)]` joins a `Vec`, not `{Self}`",
    label = "joined into one list, each value once"
)]
pub trait Union {
    /// Every item of `self` and then of `other`, each once.
    #[must_use]
    fn union(self, other: Self) -> Self;
}

impl<T: PartialEq> Union for Vec<T> {
    fn union(mut self, other: Self) -> Self {
        for item in other {
            if !self.contains(&item) {
                self.push(item);
            }
        }
        self
    }
}

/// A parameter `#[join(any)]` takes: a `bool`.
#[diagnostic::on_unimplemented(
    message = "`#[join(any)]` joins a `bool`, not `{Self}`",
    label = "true when any element says so"
)]
pub trait AnyOf {
    /// Whether `self` or `other` is true.
    #[must_use]
    fn any_of(self, other: Self) -> Self;
}

impl AnyOf for bool {
    fn any_of(self, other: Self) -> Self {
        self || other
    }
}

/// Every item of `a` and then of `b`, each once.
pub fn join_union<T: Union>(a: T, b: T) -> T {
    a.union(b)
}

/// Whether `a` or `b` is true.
pub fn join_any<T: AnyOf>(a: T, b: T) -> T {
    a.any_of(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_fold_whatever_the_order() {
        assert_eq!(join_min(3, 1), 1);
        assert_eq!(
            join_max(Duration::from_secs(1), Duration::from_secs(3)).as_secs(),
            3
        );
        assert_eq!(join_union(vec![1, 2], vec![2, 3]), [1, 2, 3]);
        assert!(join_any(false, true));
        assert!(!join_any(false, false));
        assert!(join_max(f64::NAN, 1.0).is_nan(), "a NaN stays where it was");
    }

    #[test]
    fn a_number_out_of_range_is_not_called_a_number_that_is_not() {
        let error = argument::<u32>("dismiss", 1, "id", &Value::Number(-1.0))
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("`dismiss` argument 1 (`id`) is a number, not a valid `int`")
        );
    }

    #[test]
    fn an_argument_of_another_type_names_the_types_not_the_value() {
        let error = argument::<u32>("set-level", 2, "level", &Value::from("hunter2"))
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("`set-level` argument 2 (`level`) is a string, not a valid `int`")
        );
        assert_eq!(
            arity("rescan", 0, 2).to_string(),
            "`rescan` takes 0 arguments, not 2"
        );
        assert_eq!(
            arity("set", 1, 0).to_string(),
            "`set` takes 1 argument, not 0"
        );
    }
}
