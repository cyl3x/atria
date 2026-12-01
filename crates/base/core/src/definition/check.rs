//! [`check_generated`]: whether a service's committed `.slint` files are the ones its Rust types
//! generate, for its tests.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use super::{Definition, GlobalDef};

/// Why a service's definition or its committed files fail the check.
#[derive(Debug)]
pub enum GeneratedError {
    /// The file differs from the generated text, or is missing.
    OutOfDate {
        /// The committed file.
        path: PathBuf,
        /// The global it declares.
        global: &'static str,
    },
    /// The file couldn't be written while blessing.
    Write {
        /// The file.
        path: PathBuf,
        /// What failed.
        error: std::io::Error,
    },
    /// An exported name is neither the global nor its singular, alone or followed by a capital.
    Misnamed {
        /// The global.
        global: &'static str,
        /// The names.
        names: Vec<String>,
    },
    /// A callback is named like an attempt's, which the framework generates.
    Stray {
        /// The global.
        global: &'static str,
        /// The names.
        names: Vec<&'static str>,
    },
    /// An action reports through an attempt that isn't an action's of the same global, or whose
    /// target fields have other types.
    Feeds {
        /// The global.
        global: &'static str,
        /// The actions.
        names: Vec<&'static str>,
    },
    /// The surface gave an action a second handler, which replaced the first.
    TwoHandlers {
        /// The service.
        service: &'static str,
        /// The actions.
        actions: Vec<&'static str>,
    },
    /// A doc a config author reads says how the global is filled or cites a decision.
    Boilerplate {
        /// The global.
        global: &'static str,
        /// The doc lines.
        lines: Vec<String>,
    },
}

impl fmt::Display for GeneratedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfDate { path, global } => write!(
                f,
                "{} is out of date with the Rust types of {global}: regenerate it with \
                 `ATRIA_TEST_BLESS=1 cargo test`",
                path.display()
            ),
            Self::Write { path, error } => write!(f, "writing {}: {error}", path.display()),
            Self::TwoHandlers { service, actions } => write!(
                f,
                "{service} registers {actions:?} twice: the later handler replaced the earlier"
            ),
            Self::Misnamed { global, names } => write!(
                f,
                "{names:?} aren't named after `{global}`: a type or element a service exports is \
                 the global itself or starts with its singular (`{}`) and a capital",
                singular(global)
            ),
            Self::Stray { global, names } => write!(
                f,
                "{names:?} of `{global}` end in `-attempt`, which is how an action's or a query's \
                 attempt is named: rename them, or declare the attempt with `attempt`"
            ),
            Self::Feeds { global, names } => write!(
                f,
                "{names:?} of `{global}` report through the attempt of an action that has none on \
                 `{global}`, or whose target fields have other types: `reports = <Action>` names \
                 an action of the same global with an `attempt`"
            ),
            Self::Boilerplate { global, lines } => write!(
                f,
                "the docs of `{global}` say how it is filled or cite a decision, which config \
                 authors don't need: {lines:?}"
            ),
        }
    }
}

impl std::error::Error for GeneratedError {}

/// Checks each global of `definition` against its committed file in `dir`
/// ([`GlobalDef::file`]). For a service's tests; compiling the files is the runtime's check.
///
/// A file passes when it holds what the definition generates, the names it exports follow the
/// global's (`Notifications` exports `Notification` and `NotificationServer`, never
/// `NotificationsEntry`), and its docs don't say how the global is filled or cite decisions.
/// With `ATRIA_TEST_BLESS` in the environment it writes the files first.
///
/// # Errors
///
/// An action the surface gave two handlers, refused before anything is blessed; then the first
/// check of a global that fails.
pub fn check_generated(definition: &Definition, dir: &Path) -> Result<(), GeneratedError> {
    if !definition.twice.is_empty() {
        return Err(GeneratedError::TwoHandlers {
            service: definition.service,
            actions: definition.twice.clone(),
        });
    }
    for global in &definition.globals {
        check_global(global, dir)?;
    }
    Ok(())
}

fn check_global(global: &GlobalDef, dir: &Path) -> Result<(), GeneratedError> {
    let source = global.slint();
    let path = dir.join(global.file());
    if std::env::var_os("ATRIA_TEST_BLESS").is_some() {
        fs::create_dir_all(dir)
            .and_then(|()| fs::write(&path, &source))
            .map_err(|error| GeneratedError::Write {
                path: path.clone(),
                error,
            })?;
    }
    if fs::read_to_string(&path).ok().as_deref() != Some(source.as_str()) {
        return Err(GeneratedError::OutOfDate {
            path,
            global: global.name,
        });
    }
    let names = misnamed(global.name, &global.exports());
    if !names.is_empty() {
        return Err(GeneratedError::Misnamed {
            global: global.name,
            names,
        });
    }
    let names = global.stray_attempts();
    if !names.is_empty() {
        return Err(GeneratedError::Stray {
            global: global.name,
            names,
        });
    }
    let names = global.stray_feeds();
    if !names.is_empty() {
        return Err(GeneratedError::Feeds {
            global: global.name,
            names,
        });
    }
    let lines = boilerplate(&source);
    if !lines.is_empty() {
        return Err(GeneratedError::Boilerplate {
            global: global.name,
            lines,
        });
    }
    Ok(())
}

/// The singular of a global's name: `Notifications` is `Notification`.
pub(super) fn singular(global: &str) -> &str {
    global.strip_suffix('s').unwrap_or(global)
}

/// The exported names that are neither the global nor its singular followed by a capital
/// (`OutputHead`, not `OutputsHead`).
fn misnamed<S: AsRef<str>>(global: &str, names: &[S]) -> Vec<String> {
    let singular = singular(global);
    names
        .iter()
        .map(AsRef::as_ref)
        .filter(|name| {
            let prefixed = name
                .strip_prefix(singular)
                .is_some_and(|rest| rest.chars().next().is_none_or(char::is_uppercase));
            !(*name == global || prefixed)
        })
        .map(str::to_owned)
        .collect()
}

/// The doc lines that say the global is "filled by the runtime" or cite a decision by its number.
fn boilerplate(source: &str) -> Vec<String> {
    let cites = |line: &str| {
        ["decision D", "decisions D", "(D", "ADR "]
            .iter()
            .any(|opening| {
                line.match_indices(opening).any(|(at, _)| {
                    line.get(at + opening.len()..)
                        .and_then(|rest| rest.chars().next())
                        .is_some_and(|c| c.is_ascii_digit())
                })
            })
    };
    source
        .lines()
        .filter(|line| line.trim_start().starts_with("///"))
        .filter(|line| line.contains("filled by the runtime") || cites(line))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_follow_the_singular_of_the_global() {
        let names = ["Output", "OutputHead", "Outputs"];
        assert_eq!(misnamed("Outputs", &names), Vec::<&str>::new());
        assert_eq!(
            misnamed("Notifications", &["NotificationServer", "Notifications"]),
            Vec::<&str>::new()
        );
        assert_eq!(
            misnamed("Outputs", &["OutputsHead", "Head", "Outputsx"]),
            ["OutputsHead", "Head", "Outputsx"]
        );
        assert_eq!(
            misnamed("Audio", &["Audios", "Audible"]),
            ["Audios", "Audible"]
        );
    }

    #[test]
    fn a_doc_with_boilerplate_or_a_decision_is_found() {
        // the numbers are built, so the source itself cites nothing
        let (old, adr) = (format!("D{}", 18), format!("ADR {:04}", 12));
        let noisy = [
            "/// The clock, filled by the runtime.".to_owned(),
            format!("/// Starts it (decision {old})."),
            format!("/// A pure one ({old})."),
            format!("/// See {adr}."),
        ]
        .join("\n");
        assert_eq!(boilerplate(&noisy).len(), 4);
        let plain = [
            format!("// Generated (decision {old})."),
            "/// The clock, and (D) nothing.".to_owned(),
            "/// Wants 2 (days), an ADR of sorts.".to_owned(),
        ]
        .join("\n");
        assert_eq!(boilerplate(&plain), Vec::<String>::new());
    }
}
