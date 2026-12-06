//! [`Settings`]: the values of `settings.toml`, for the config's own `Settings` global. Converting
//! them to the global's property types is the runtime's: only it knows them from the compiled
//! config.

use std::collections::BTreeMap;
use std::path::Path;

use atria_core::Place;

use crate::{Problem, document};

/// The one top-level key of `settings.toml` that belongs to the runtime: the `Settings` global of
/// a config never sees it, and the services read what they need under it through
/// [`Settings::runtime`], so every other key is the config's.
///
/// - `atria.lock`: the lock's authentication methods, `[atria.lock.methods.<id>]` with `label`,
///   `passive` and `pam-service` (see `atria_lock::methods::from_settings`). The methods are read
///   once per process: a reload doesn't change them. A passive method's PAM stack must not use
///   `pam_faillock`, in its file or any file it includes: its failed conversations would count
///   toward locking the password out, so such a method is unavailable and never started.
///
/// - `atria.sketch`: the drawing service's options (`Sketch`), read once per process; see
///   `atria_sketch::Options::from_settings` and the settings reference for the keys. A value that
///   doesn't fit is logged and keeps its default.
pub const RUNTIME_KEY: &str = "atria";

/// The keys the runtime reads under [`RUNTIME_KEY`].
pub const RUNTIME_TABLES: [&str; 2] = ["lock", "sketch"];

/// The top-level keys of `settings.toml` with their values, by key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    values: BTreeMap<String, Setting>,
}

/// One value of `settings.toml` and where it is, so a value that doesn't fit its property is
/// reported at the right place.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    /// The value as written; a table for a `[section]` or an inline table.
    pub value: toml::Value,
    /// Where the value starts: after the `=`, or at the `[section]` header.
    pub position: Place,
}

impl Settings {
    /// Loads `settings.toml` at `path`. A missing file has no settings.
    ///
    /// Reads the file synchronously: call it at startup or where blocking is allowed.
    ///
    /// # Errors
    ///
    /// When the file exists but can't be read or isn't valid TOML: one problem. The caller picks
    /// the fallback, no settings at startup and the settings in use on reload.
    pub fn load(path: &Path) -> Result<Self, Problem> {
        let values = document::read(path)?
            .into_iter()
            .map(|entry| {
                let setting = Setting {
                    value: entry.value,
                    position: entry.value_position,
                };
                (entry.key, setting)
            })
            .collect();
        Ok(Self { values })
    }

    /// The setting under the top-level `key`, or `None` when the file doesn't set it or the key
    /// is the runtime's ([`RUNTIME_KEY`]).
    pub fn get(&self, key: &str) -> Option<&Setting> {
        self.values.get(key).filter(|_| key != RUNTIME_KEY)
    }

    /// What the file sets under `key` of the runtime's table ([`RUNTIME_KEY`]), `atria.<key>`, or
    /// `None` when it doesn't.
    pub fn runtime(&self, key: &str) -> Option<&toml::Value> {
        self.values.get(RUNTIME_KEY)?.value.get(key)
    }

    /// The keys under the runtime's table that the runtime doesn't read, with where the table
    /// starts: a typo there would otherwise change nothing without a word.
    pub fn unknown_runtime_keys(&self) -> Option<(Place, Vec<&str>)> {
        let setting = self.values.get(RUNTIME_KEY)?;
        let table = setting.value.as_table()?;
        let unknown: Vec<&str> = table
            .keys()
            .map(String::as_str)
            .filter(|key| !RUNTIME_TABLES.contains(key))
            .collect();
        (!unknown.is_empty()).then_some((setting.position, unknown))
    }

    /// Every setting of the config's `Settings` global with its key, ordered by key.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Setting)> {
        self.values
            .iter()
            .filter(|(key, _)| key.as_str() != RUNTIME_KEY)
            .map(|(key, setting)| (key.as_str(), setting))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use toml::Value;

    use super::*;

    fn at(position: Place) -> (usize, usize) {
        (position.line, position.column)
    }

    #[test]
    fn a_missing_file_has_no_settings() {
        let dir = TempDir::new().unwrap();
        let settings = Settings::load(&dir.path().join("settings.toml")).unwrap();
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn keeps_every_value_with_its_position() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(
            &path,
            "terminal = \"foot\"\nicons = [\"a\", \"b\"]\nbar = { height = 24 }\n\n[rules]\nfirefox = \"web\"\n",
        )
        .unwrap();
        let settings = Settings::load(&path).unwrap();

        let keys: Vec<_> = settings.iter().map(|(key, _)| key).collect();
        assert_eq!(keys, ["bar", "icons", "rules", "terminal"]);

        let terminal = settings.get("terminal").unwrap();
        assert_eq!(terminal.value, Value::String("foot".to_owned()));
        assert_eq!(at(terminal.position), (1, 12));

        let icons = settings.get("icons").unwrap();
        assert_eq!(icons.value, Value::try_from(["a", "b"]).unwrap());
        assert_eq!(at(icons.position), (2, 9));

        let bar = settings.get("bar").unwrap();
        assert_eq!(bar.value.get("height"), Some(&Value::Integer(24)));
        assert_eq!(at(bar.position), (3, 7));

        let rules = settings.get("rules").unwrap();
        assert_eq!(
            rules.value.get("firefox"),
            Some(&Value::String("web".to_owned()))
        );
        assert_eq!(at(rules.position), (5, 1));

        assert_eq!(settings.get("missing"), None);
    }

    #[test]
    fn the_runtimes_key_is_not_the_configs_setting() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(
            &path,
            "terminal = \"foot\"\n[atria.lock.methods.password]\nlabel = \"Password\"\n",
        )
        .unwrap();
        let settings = Settings::load(&path).unwrap();
        let keys: Vec<_> = settings.iter().map(|(key, _)| key).collect();
        assert_eq!(keys, ["terminal"]);
        assert!(settings.get("atria").is_none());
        let lock = settings.runtime("lock").unwrap();
        assert_eq!(
            lock.get("methods")
                .and_then(|methods| methods.get("password"))
                .and_then(|password| password.get("label")),
            Some(&Value::String("Password".to_owned()))
        );
        assert!(settings.runtime("terminal").is_none());
    }

    #[test]
    fn an_unknown_key_under_the_runtimes_table_is_found() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "a = 1\n[atria.lok.methods]\n[atria.lock]\n").unwrap();
        let settings = Settings::load(&path).unwrap();
        let (position, keys) = settings.unknown_runtime_keys().unwrap();
        assert_eq!(keys, ["lok"]);
        assert!(position.line >= 2);
        fs::write(&path, "[atria.lock]\n").unwrap();
        assert!(
            Settings::load(&path)
                .unwrap()
                .unknown_runtime_keys()
                .is_none()
        );
    }

    #[test]
    fn a_top_level_lock_table_is_the_configs_and_not_the_runtimes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "[lock.methods.password]\n").unwrap();
        let settings = Settings::load(&path).unwrap();
        assert!(settings.runtime("lock").is_none());
        assert!(settings.get("lock").is_some());
    }

    #[test]
    fn an_unparsable_file_is_one_problem() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, "a = 1\nb = [1, 2\n").unwrap();
        let problem = Settings::load(&path).unwrap_err();
        assert_eq!(problem.path, path);
        assert!(problem.position.is_some_and(|position| position.line >= 2));
    }

    #[test]
    fn an_unreadable_file_is_one_problem_without_a_position() {
        let dir = TempDir::new().unwrap();
        // a directory can't be read as a file
        let problem = Settings::load(dir.path()).unwrap_err();
        assert_eq!(problem.position, None);
        assert!(problem.message.starts_with("can't read: "));
    }
}
