//! A definition's [`Value`]s as the interpreter's and back: what a service shows a window, what
//! a window's call passes.

use std::borrow::Cow;
use std::rc::Rc;

use atria_core::definition::{Color, Value};
use atria_framework::models::sync_rows;
use i_slint_core::cursor::MouseCursorInner;
use i_slint_core::items::BuiltInMouseCursor;
use slint::{Brush, Image, Model as _, ModelRc, SharedPixelBuffer, VecModel};
use zeroize::Zeroize as _;

use super::linked::Linked;
use crate::bridge::same;

/// The Slint type of a cursor, which the interpreter holds as its own value, not an enumeration's.
const MOUSE_CURSOR: &str = "MouseCursor";

/// The enumeration the interpreter names a built-in cursor's variants by.
const BUILT_IN_MOUSE_CURSOR: &str = "BuiltInMouseCursor";

/// `value` as an interpreter value. With `in_place`, a list keeps the model `linked` holds for
/// its path (see [`Linked::nested_list`]), which its rows are synced into, so a struct holding it
/// stays equal while nothing in the list changed; `path` is the list's place and is restored on
/// return. Without it every list is a new model.
pub(crate) fn to_slint(
    value: &Value,
    mut in_place: Option<(&Linked, &mut String)>,
) -> slint_interpreter::Value {
    match value {
        Value::Bool(value) => slint_interpreter::Value::Bool(*value),
        Value::Number(value) => slint_interpreter::Value::Number(*value),
        Value::String(value) => slint_interpreter::Value::String(value.as_str().into()),
        Value::List(items) => match in_place {
            Some((linked, path)) => {
                let model = linked.nested_list(path);
                let length = path.len();
                let rows: Vec<_> = items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        path.extend(["[", &index.to_string(), "]"]);
                        let row = to_slint(item, Some((linked, &mut *path)));
                        path.truncate(length);
                        row
                    })
                    .collect();
                // one key for every row matches them by position
                sync_rows(&model, &rows, |_| (), same);
                slint_interpreter::Value::Model(ModelRc::from(model))
            }
            None => list(items.iter().map(|item| to_slint(item, None)).collect()),
        },
        Value::Struct(fields) => slint_interpreter::Value::Struct(
            fields
                .iter()
                .map(|(name, value)| {
                    let converted = match in_place.as_mut() {
                        Some((linked, path)) => {
                            let length = path.len();
                            path.extend([".", name]);
                            let converted = to_slint(value, Some((*linked, &mut **path)));
                            path.truncate(length);
                            converted
                        }
                        None => to_slint(value, None),
                    };
                    (name.clone().into_owned(), converted)
                })
                .collect(),
        ),
        Value::Enum { name, variant } if name == MOUSE_CURSOR => {
            // `MouseCursor`'s variants are Slint's names, so the default is never reached
            let cursor = BuiltInMouseCursor::try_from(slint_interpreter::Value::EnumerationValue(
                BUILT_IN_MOUSE_CURSOR.to_owned(),
                variant.to_string(),
            ))
            .unwrap_or_default();
            slint_interpreter::Value::MouseCursorInner(MouseCursorInner::BuiltIn(cursor))
        }
        Value::Enum { name, variant } => {
            slint_interpreter::Value::EnumerationValue(name.to_string(), variant.to_string())
        }
        Value::Color(Color {
            red,
            green,
            blue,
            alpha,
        }) => slint_interpreter::Value::Brush(Brush::SolidColor(slint::Color::from_argb_u8(
            *alpha, *red, *green, *blue,
        ))),
        Value::Image(picture) => slint_interpreter::Value::Image(
            picture
                .as_ref()
                .and_then(|picture| {
                    picture.made(|width, height, rgba| {
                        Image::from_rgba8_premultiplied(SharedPixelBuffer::clone_from_slice(
                            rgba, width, height,
                        ))
                    })
                })
                .unwrap_or_default(),
        ),
    }
}

/// A list of `rows`, a model of its own.
pub(crate) fn list(rows: Vec<slint_interpreter::Value>) -> slint_interpreter::Value {
    slint_interpreter::Value::Model(ModelRc::new(VecModel::from(rows)))
}

/// `rows`, synced into `model` as the model of a list answer evaluated inside a binding: a row
/// that changed is replaced, never set, since setting one notifies a `for` that is evaluating
/// this very binding.
pub(crate) fn replacing_rows_into(
    model: &Rc<VecModel<slint_interpreter::Value>>,
    rows: &[slint_interpreter::Value],
) -> slint_interpreter::Value {
    sync_rows(model, rows, Clone::clone, |_, _| true);
    slint_interpreter::Value::Model(ModelRc::from(Rc::clone(model)))
}

/// A callback's argument; `None` for an image or anything else a definition can't take, and for a
/// list or struct holding one.
pub(crate) fn from_slint(value: &slint_interpreter::Value) -> Option<Value> {
    match value {
        slint_interpreter::Value::Bool(value) => Some(Value::Bool(*value)),
        slint_interpreter::Value::Number(value) => Some(Value::Number(*value)),
        slint_interpreter::Value::String(value) => Some(Value::String(value.to_string())),
        slint_interpreter::Value::Model(items) => items
            .iter()
            .map(|item| from_slint(&item))
            .collect::<Option<_>>()
            .map(Value::List),
        slint_interpreter::Value::Struct(fields) => fields
            .iter()
            .map(|(name, value)| from_slint(value).map(|value| (name.to_owned().into(), value)))
            .collect::<Option<Vec<(Cow<'static, str>, Value)>>>()
            .map(|mut fields| {
                // the interpreter keeps fields in a hash map: sorted, equal structs are equal
                fields.sort_by(|(a, _), (b, _)| a.cmp(b));
                Value::Struct(fields)
            }),
        slint_interpreter::Value::EnumerationValue(name, variant) => Some(Value::Enum {
            name: name.clone().into(),
            variant: variant.clone().into(),
        }),
        slint_interpreter::Value::Brush(Brush::SolidColor(color)) => Some(Value::Color(Color {
            red: color.red(),
            green: color.green(),
            blue: color.blue(),
            alpha: color.alpha(),
        })),
        slint_interpreter::Value::MouseCursorInner(MouseCursorInner::BuiltIn(cursor)) => {
            match slint_interpreter::Value::from(*cursor) {
                slint_interpreter::Value::EnumerationValue(_, variant) => Some(Value::Enum {
                    name: MOUSE_CURSOR.into(),
                    variant: variant.into(),
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Every argument of a call; `None` when one can't be taken.
pub(crate) fn arguments(args: &[slint_interpreter::Value]) -> Option<Vec<Value>> {
    args.iter().map(from_slint).collect()
}

/// Overwrites the text of `values`, which [`from_slint`] copied out of the toolkit's values: a
/// callback's argument can be a password, and this copy is ours to wipe. The toolkit's own copy
/// isn't.
pub(crate) fn wipe(values: &mut [Value]) {
    for value in values {
        match value {
            Value::String(text) => text.zeroize(),
            Value::List(items) => wipe(items),
            Value::Struct(fields) => {
                for (_, field) in fields {
                    wipe(std::slice::from_mut(field));
                }
            }
            Value::Bool(_)
            | Value::Number(_)
            | Value::Enum { .. }
            | Value::Image(_)
            | Value::Color(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_cross_both_ways() {
        let value = Value::Struct(vec![
            ("id".into(), Value::from("a")),
            ("level".into(), Value::variant("SampleLevel", "power-off")),
            ("cores".into(), Value::List(vec![Value::Number(0.5)])),
        ]);
        let back = from_slint(&to_slint(&value, None)).unwrap();
        let mut sorted = match value {
            Value::Struct(fields) => fields,
            _ => Vec::new(),
        };
        sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
        assert_eq!(back, Value::Struct(sorted));
        assert_eq!(
            from_slint(&slint_interpreter::Value::Image(Image::default())),
            None
        );
    }

    /// An answer of 948 rows, as `LaunchSearch.search` gives one with `limit` 0, as the model a
    /// config iterates. Printed with `--nocapture`; the assertion guards the order of magnitude.
    #[test]
    fn a_launch_search_answer_of_948_rows_becomes_a_model_quickly() {
        use atria_applications::LaunchSearchItem;
        use atria_core::definition::Shape as _;

        let rows: Vec<Value> = (0..948)
            .map(|number| {
                LaunchSearchItem {
                    source: "applications".to_owned(),
                    id: format!("org.example.App{number}.desktop"),
                    title: format!("Application {number}"),
                    detail: "Web Browser".to_owned(),
                    icon: "firefox".to_owned(),
                    keywords: String::new(),
                    launches: 3,
                }
                .to_value()
            })
            .collect();
        let answer = Value::List(rows);
        let fastest = (0..20)
            .map(|_round| {
                let started = std::time::Instant::now();
                let model = to_slint(&answer, None);
                (started.elapsed(), model)
            })
            .map(|(elapsed, _model)| elapsed)
            .min()
            .unwrap_or_default();
        eprintln!("948 rows to a model: {fastest:?}");
        let budget_ms = if cfg!(debug_assertions) { 40 } else { 8 };
        assert!(fastest.as_millis() < budget_ms, "{fastest:?}");
    }

    #[test]
    fn colours_and_cursors_cross_both_ways() {
        let color = Value::Color(Color {
            red: 1,
            green: 2,
            blue: 3,
            alpha: 4,
        });
        assert_eq!(from_slint(&to_slint(&color, None)), Some(color));
        for variant in ["default", "none", "no-drop", "col-resize", "nesw-resize"] {
            let cursor = Value::variant("MouseCursor", variant);
            assert_eq!(from_slint(&to_slint(&cursor, None)), Some(cursor));
        }
        let gradient = slint_interpreter::Value::Brush(Brush::LinearGradient(
            slint::private_unstable_api::re_exports::LinearGradientBrush::new(0.0, []),
        ));
        assert_eq!(from_slint(&gradient), None);
    }

    #[test]
    fn the_builtin_enums_and_the_modifiers_cross_as_the_interpreter_holds_them() {
        use atria_core::definition::{KeyboardModifiers, PointerEventKind, Shape as _};
        let kind = PointerEventKind::Move.to_value();
        assert_eq!(
            to_slint(&kind, None),
            slint_interpreter::Value::EnumerationValue("PointerEventKind".into(), "move".into())
        );
        let keys = KeyboardModifiers {
            shift: true,
            ..KeyboardModifiers::default()
        };
        let back = from_slint(&to_slint(&keys.to_value(), None)).unwrap();
        assert_eq!(KeyboardModifiers::from_value(&back), Some(keys));
    }

    #[test]
    fn a_wiped_argument_keeps_no_text() {
        let mut values = vec![Value::List(vec![Value::from("hunter2")])];
        wipe(&mut values);
        assert_eq!(values, [Value::List(vec![Value::from("")])]);
    }
}
