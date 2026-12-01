//! The types an attempt has in a config: the library's `AttemptStatus`, per global its
//! `<Global>Attempt`, and per reason enum its failure struct, named after
//! it (`NetworkFailureReason`, `NetworkFailure`).

use std::borrow::Cow;
use std::marker::PhantomData;

use super::attempts::{AttemptStatus, AttemptValue, Failed, Shared};
use super::slint::{begin, struct_field};
use super::{Declarations, Shape, Value, View};

/// The library file that declares [`AttemptStatus`].
pub(super) const LIBRARY_FILE: &str = "attempt.slint";

impl AttemptStatus {
    /// The variant's name as the library declares it.
    pub const fn variant(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Waiting => "waiting",
            Self::Busy => "busy",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

impl Shape for AttemptStatus {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("AttemptStatus")
    }

    /// The library declares it: the generated file imports it.
    fn declare(declarations: &mut Declarations) {
        declarations.import("AttemptStatus", LIBRARY_FILE);
    }

    fn to_value(&self) -> Value {
        Value::variant("AttemptStatus", self.variant())
    }

    fn from_value(value: &Value) -> Option<Self> {
        let Value::Enum { name, variant } = value else {
            return None;
        };
        if name != "AttemptStatus" {
            return None;
        }
        [
            Self::Idle,
            Self::Waiting,
            Self::Busy,
            Self::Done,
            Self::Failed,
        ]
        .into_iter()
        .find(|status| status.variant() == variant)
    }
}

/// A service's failure reasons (`#[derive(FailureReason)]`): an enum of unit variants whose Slint
/// name ends in `FailureReason`, and which starts with the six shared reasons.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a failure reason",
    note = "derive it: `#[derive(Shape, FailureReason)]`, with the shared variants first"
)]
pub trait FailureReason: Shape + Copy + Default + 'static {
    /// The value of this enum for a shared reason.
    fn shared(shared: Shared) -> Self;

    /// Every variant's Slint name, in order.
    const VARIANTS: &'static [&'static str];
}

/// Why a call failed: a reason a config decides on, and a line for a person. The Slint struct is
/// named after the reason's enum: `NetworkFailureReason` has `NetworkFailure`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Failure<R> {
    /// The reason.
    pub reason: R,
    /// A line for a person; never parsed.
    pub detail: String,
}

impl<R> Failure<R> {
    /// A failure for `reason`, with `detail` for a person.
    pub fn new(reason: R, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

impl<R: FailureReason> Failure<R> {
    /// The failure a table holds, if its reason is a variant of `R`.
    pub(crate) fn from_failed(failed: &Failed) -> Option<Self> {
        let reason = R::from_value(&Value::Enum {
            name: R::slint_type(),
            variant: failed.reason.clone(),
        })?;
        Some(Self::new(reason, failed.detail.clone()))
    }

    /// A failure with a shared reason.
    pub fn shared(shared: Shared, detail: impl Into<String>) -> Self {
        Self::new(R::shared(shared), detail)
    }
}

fn failure_name<R: Shape>() -> String {
    let reason = R::slint_type();
    reason
        .strip_suffix("Reason")
        .map_or_else(|| format!("{reason}Failure"), str::to_owned)
}

impl<R: FailureReason> Shape for Failure<R> {
    const IS_STRUCT: bool = true;

    fn slint_type() -> Cow<'static, str> {
        Cow::Owned(failure_name::<R>())
    }

    fn declare(declarations: &mut Declarations) {
        let name = failure_name::<R>();
        if declarations.contains(&name) {
            return;
        }
        R::declare(declarations);
        let mut text = begin(
            "struct",
            "Why a call failed: the reason to decide on, and a line for a person.",
            &name,
        );
        struct_field(
            &mut text,
            None,
            "The reason, to decide on.",
            "reason",
            &R::slint_type(),
        );
        struct_field(
            &mut text,
            None,
            "A line for a person: why it failed. Never parsed.",
            "detail",
            "string",
        );
        text.push('}');
        declarations.push(name, text);
    }

    fn to_value(&self) -> Value {
        Value::record([
            ("reason", self.reason.to_value()),
            ("detail", Value::String(self.detail.clone())),
        ])
    }

    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            reason: R::from_value(value.field("reason")?)?,
            detail: value.field("detail")?.as_str()?.to_owned(),
        })
    }
}

/// How the latest call of an action on a target went, as a global's config type.
///
/// It holds the status, and the failure while it has failed. It is named after the global's
/// singular: `NetworkAttempt`, `CalculatorAttempt` for `Calculator`.
#[derive(Debug)]
pub struct AttemptType<V, R> {
    marker: PhantomData<fn() -> (V, R)>,
}

fn attempt_name<V: View>() -> String {
    format!("{}Attempt", super::check::singular(V::GLOBAL))
}

impl<V: View, R: FailureReason> Shape for AttemptType<V, R> {
    const IS_STRUCT: bool = true;

    fn slint_type() -> Cow<'static, str> {
        Cow::Owned(attempt_name::<V>())
    }

    fn declare(declarations: &mut Declarations) {
        let name = attempt_name::<V>();
        if declarations.contains(&name) {
            return;
        }
        AttemptStatus::declare(declarations);
        Failure::<R>::declare(declarations);
        let mut text = begin(
            "struct",
            "How the latest call of an action on a target went. `failure` is meaningful while \
             `status` is `failed`.",
            &name,
        );
        struct_field(
            &mut text,
            None,
            "Where the attempt is.",
            "status",
            "AttemptStatus",
        );
        struct_field(
            &mut text,
            None,
            "Why it failed, while `status` is `failed`.",
            "failure",
            &Failure::<R>::slint_type(),
        );
        text.push('}');
        declarations.push(name, text);
    }

    fn to_value(&self) -> Value {
        AttemptsDef::of::<V, R>().value(&AttemptValue::IDLE)
    }

    fn from_value(_value: &Value) -> Option<Self> {
        None
    }
}

/// What a global with attempts declares, as plain data: its types, and the reason's variants.
#[derive(Debug, Clone)]
pub struct AttemptsDef {
    /// The Slint name of the global's attempt struct.
    pub attempt_type: Cow<'static, str>,
    /// The Slint name of its failure struct.
    pub failure_type: Cow<'static, str>,
    /// The Slint name of its reason enum.
    pub reason_type: Cow<'static, str>,
    /// The reason's variants, as [`FailureReason::VARIANTS`].
    pub variants: &'static [&'static str],
}

impl AttemptsDef {
    pub(super) fn of<V: View, R: FailureReason>() -> Self {
        Self {
            attempt_type: AttemptType::<V, R>::slint_type(),
            failure_type: Failure::<R>::slint_type(),
            reason_type: R::slint_type(),
            variants: R::VARIANTS,
        }
    }

    /// The config's value of `attempt`. A reason the global's enum doesn't have (a service
    /// returned another's) is logged and shown as the first, `failed`.
    pub fn value(&self, attempt: &AttemptValue) -> Value {
        let (variant, detail) = match &attempt.failed {
            Some(failed) => (failed.reason.as_ref(), failed.detail.as_str()),
            None => ("failed", ""),
        };
        let variant = self
            .variants
            .iter()
            .find(|known| **known == variant)
            .copied()
            .unwrap_or_else(|| {
                tracing::error!(reason = variant, "not a variant of {}", self.reason_type);
                "failed"
            });
        Value::record([
            ("status", attempt.status.to_value()),
            (
                "failure",
                Value::record([
                    (
                        "reason",
                        Value::Enum {
                            name: self.reason_type.clone(),
                            variant: Cow::Borrowed(variant),
                        },
                    ),
                    ("detail", Value::String(detail.to_owned())),
                ]),
            ),
        ])
    }
}

/// An action's attempt, as the derive declares it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptDecl {
    /// The name of the pure callback, `<action>-attempt`.
    pub callback: &'static str,
    /// The positions among the action's arguments of the fields that name its target, in the
    /// order the attempt callback takes them.
    pub target: &'static [usize],
}

/// The attempt an action reports through, when it has none of its own
/// (`#[action(reports = Save)]`).
///
/// A call of it begins that action's attempt, as a call of that action does, and its handler ends
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedDecl {
    /// The name of the action whose attempt it is.
    pub action: &'static str,
    /// The positions among this action's arguments of the fields that name the target, in the
    /// order the other action's target is named.
    pub target: &'static [usize],
}

/// What can name an attempt's target: a string, a flag, an integer or an enum, never a float, a
/// list or a secret.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't name a target",
    label = "a target is a string, a number without a fraction, a flag or an enum",
    note = "not a secret, a list or a float"
)]
pub trait AttemptTarget {}

impl AttemptTarget for String {}
impl AttemptTarget for bool {}
impl AttemptTarget for i32 {}
impl AttemptTarget for u8 {}
impl AttemptTarget for u16 {}
impl AttemptTarget for u32 {}
impl AttemptTarget for i64 {}
impl AttemptTarget for u64 {}
