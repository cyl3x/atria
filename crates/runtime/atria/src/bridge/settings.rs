//! The settings conversion: the values of `settings.toml` as the values of the `Settings` global's
//! properties, and the properties themselves.

use i_slint_compiler::{langtype::Type, native_class::PropertyVisibility};
use slint::{Brush, Color, ModelRc, VecModel};
use slint_interpreter::{ComponentInstance, Value, default_value_for_type};

/// A property of the config's `Settings` global.
pub(super) struct SettingProperty {
    pub(super) name: String,
    pub(super) ty: Type,
    pub(super) default: Value,
}

/// The `Settings` global's input properties and their values now; empty without the global.
pub(super) fn settings_of(instance: &ComponentInstance) -> Vec<SettingProperty> {
    let definition = instance.definition();
    let Some(properties) = definition.global_properties_and_callbacks("Settings") else {
        return Vec::new();
    };
    properties
        .filter(|(_, (ty, visibility))| {
            matches!(
                visibility,
                PropertyVisibility::Input | PropertyVisibility::InOut
            ) && !matches!(ty, Type::Callback(_) | Type::Function(_))
        })
        .filter_map(|(name, (ty, _))| {
            let default = instance.get_global_property("Settings", &name).ok()?;
            Some(SettingProperty { name, ty, default })
        })
        .collect()
}

/// `value` as a value of type `ty`, which the setting at `path` (`theme.radius`) holds.
///
/// A table converts field by field, starting from `base`: a field that is unknown or doesn't fit
/// is a message in `problems` and keeps `base`'s value, and the others apply. Anything else
/// converts whole or not at all, an array included: `None`, with a message.
pub(crate) fn from_toml(
    value: &toml::Value,
    ty: &Type,
    base: &Value,
    path: &str,
    problems: &mut Vec<String>,
) -> Option<Value> {
    if let (Type::Struct(fields), toml::Value::Table(table), Value::Struct(base)) =
        (ty, value, base)
    {
        let mut result = base.clone();
        for (key, value) in table {
            let field_path = format!("{path}.{key}");
            let Some((name, field)) = fields.fields.iter().find(|(name, _)| same_name(name, key))
            else {
                problems.push(format!("`{field_path}`: `{path}` has no field `{key}`"));
                continue;
            };
            let base = result
                .get_field(name)
                .cloned()
                .unwrap_or_else(|| default_value_for_type(field));
            if let Some(converted) = from_toml(value, field, &base, &field_path, problems) {
                result.set_field(name.to_string(), converted);
            }
        }
        return Some(Value::Struct(result));
    }
    let converted = convert_whole(value, ty);
    if converted.is_none() {
        problems.push(format!("`{path}` expects {}", describe(ty)));
    }
    converted
}

/// `value` as a value of type `ty`, or `None` when any part of it doesn't fit.
fn convert_whole(value: &toml::Value, ty: &Type) -> Option<Value> {
    Some(match (ty, value) {
        (Type::Int32, toml::Value::Integer(integer)) => {
            Value::Number(f64::from(i32::try_from(*integer).ok()?))
        }
        (Type::LogicalLength, toml::Value::Integer(integer)) => {
            Value::Number(f64::from(i32::try_from(*integer).ok()?) * PX_PER_PT)
        }
        (Type::LogicalLength, toml::Value::Float(float)) if float.is_finite() => {
            Value::Number(*float * PX_PER_PT)
        }
        (Type::LogicalLength, toml::Value::String(text)) => {
            Value::Number(with_unit(text, &[("px", 1.0), ("pt", PX_PER_PT)])?)
        }
        (Type::Duration, toml::Value::String(text)) => {
            Value::Number(with_unit(text, &[("ms", 1.0), ("s", 1000.0)])?)
        }
        (
            Type::Float32
            | Type::Duration
            | Type::PhysicalLength
            | Type::Rem
            | Type::Angle
            | Type::Percent,
            toml::Value::Integer(integer),
        ) => Value::Number(f64::from(i32::try_from(*integer).ok()?)),
        (
            Type::Float32
            | Type::Duration
            | Type::PhysicalLength
            | Type::Rem
            | Type::Angle
            | Type::Percent,
            toml::Value::Float(float),
        ) if float.is_finite() => Value::Number(*float),
        (Type::String, toml::Value::String(text)) => Value::String(text.as_str().into()),
        (Type::Bool, toml::Value::Boolean(flag)) => Value::Bool(*flag),
        (Type::Color | Type::Brush, toml::Value::String(text)) => {
            Value::Brush(Brush::SolidColor(colour(text)?))
        }
        (Type::Enumeration(enumeration), toml::Value::String(text)) => {
            let known = enumeration
                .values
                .iter()
                .any(|known| same_name(known, text));
            if !known {
                return None;
            }
            Value::EnumerationValue(enumeration.name.to_string(), text.replace('_', "-"))
        }
        (Type::Struct(_), toml::Value::Table(_)) => {
            let mut problems = Vec::new();
            let converted = from_toml(value, ty, &default_value_for_type(ty), "", &mut problems);
            if !problems.is_empty() {
                return None;
            }
            converted?
        }
        (Type::Array(row), toml::Value::Array(items)) => {
            let rows = items
                .iter()
                .map(|item| convert_whole(item, row))
                .collect::<Option<Vec<_>>>()?;
            Value::Model(ModelRc::new(VecModel::from(rows)))
        }
        _ => return None,
    })
}

/// Logical pixels in a point, as in Slint's `pt`.
const PX_PER_PT: f64 = 4.0 / 3.0;

/// The number in `text` times the factor of the unit that ends it, where `units` lists
/// the suffixes; a suffix that ends another comes after it.
fn with_unit(text: &str, units: &[(&str, f64)]) -> Option<f64> {
    let (number, factor) = units
        .iter()
        .find_map(|(unit, factor)| Some((text.strip_suffix(unit)?, factor)))?;
    let number: f64 = number.trim().parse().ok()?;
    number.is_finite().then_some(number * factor)
}

/// `name` in `PascalCase`: the name of the global a table called `name` fills.
pub(super) fn pascal_case(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|word| !word.is_empty())
        .flat_map(|word| {
            let mut letters = word.chars();
            letters
                .next()
                .into_iter()
                .flat_map(char::to_uppercase)
                .chain(letters)
        })
        .collect()
}

/// Whether two names are the same in Slint, where `-` and `_` are interchangeable.
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(a, b)| a == b || matches!((a, b), (b'-', b'_') | (b'_', b'-')))
}

/// What a value of type `ty` is, phrased to follow "expects" or "takes".
fn describe(ty: &Type) -> String {
    match ty {
        Type::Int32 => "a whole number".into(),
        Type::LogicalLength => r#"a number of points, or a size like "12px""#.into(),
        Type::Duration => r#"a number of milliseconds, or a time like "1.5s""#.into(),
        Type::Float32 | Type::PhysicalLength | Type::Rem | Type::Angle | Type::Percent => {
            "a number".into()
        }
        Type::String => "a string".into(),
        Type::Bool => "true or false".into(),
        Type::Color | Type::Brush => r##"a colour "#rrggbb" or "#rrggbbaa""##.into(),
        Type::Enumeration(enumeration) => {
            let values: Vec<&str> = enumeration.values.iter().map(AsRef::as_ref).collect();
            format!("one of {}", values.join(", "))
        }
        Type::Struct(_) => "a table of the struct's fields".into(),
        Type::Array(row) => format!("an array, each {}", describe(row)),
        _ => "a value this file can't express yet".into(),
    }
}

/// `#rrggbb` or `#rrggbbaa`.
fn colour(text: &str) -> Option<Color> {
    let hex = text
        .strip_prefix('#')
        .filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
    let value = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => {
            let [_, red, green, blue] = value.to_be_bytes();
            Some(Color::from_rgb_u8(red, green, blue))
        }
        8 => {
            let [red, green, blue, alpha] = value.to_be_bytes();
            Some(Color::from_argb_u8(alpha, red, green, blue))
        }
        _ => None,
    }
}
