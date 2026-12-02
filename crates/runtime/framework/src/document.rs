//! Reading settings.toml into its top-level keys, with positions.
//! What the keys mean is the caller's.

use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;
use toml::Spanned;
use toml::Value;
use toml::de::{DeTable, DeValue, ValueDeserializer};

use atria_core::Place;

use crate::Problem;
use crate::problem::place_at;

/// A key and its value.
#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) key: String,
    pub(crate) value: Value,
    pub(crate) value_position: Place,
}

/// Reads the file's top-level entries, ordered by key. A missing file has none.
///
/// Fails with one [`Problem`] when the file can't be read or isn't valid TOML.
pub(crate) fn read(path: &Path) -> Result<Vec<Entry>, Problem> {
    let parsed = parse(path, |text, table| {
        table
            .into_iter()
            .map(|(key, value)| entry(path, text, key, value))
            .collect()
    })?;
    Ok(parsed.unwrap_or_default())
}

/// Parses the file and hands its text and top-level table to `read`; `None` for a missing file.
fn parse<T>(
    path: &Path,
    read: impl FnOnce(&str, DeTable<'_>) -> Result<T, Problem>,
) -> Result<Option<T>, Problem> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Problem {
                path: path.to_owned(),
                position: None,
                message: format!("can't read: {error}"),
            });
        }
    };
    let table = DeTable::parse(&text).map_err(|error| problem(path, &text, &error))?;
    read(&text, table.into_inner()).map(Some)
}

fn problem(path: &Path, text: &str, error: &toml::de::Error) -> Problem {
    Problem {
        path: path.to_owned(),
        position: error.span().map(|span| place_at(text, span)),
        message: error.message().to_owned(),
    }
}

fn entry(
    path: &Path,
    text: &str,
    key: Spanned<Cow<'_, str>>,
    value: Spanned<DeValue<'_>>,
) -> Result<Entry, Problem> {
    let value_position = place_at(text, value.span());
    // numbers are only range-checked here, so this is where `x = 99999999999999999999` fails
    let value = Value::deserialize(ValueDeserializer::from(value))
        .map_err(|error| problem(path, text, &error))?;
    Ok(Entry {
        key: key.into_inner().into_owned(),
        value,
        value_position,
    })
}
