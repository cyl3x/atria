//! The config's own state, shared between its windows. The properties of a `State` global the
//! config exports are the same in every window and keep their values across reloads; those of a
//! `Saved` global also across restarts, in `$XDG_STATE_HOME/atria/saved.json`.
//!
//! Each property has one common property, and every window's copy is linked to it with
//! `Property::link_two_way` when the window is created, as the service globals are. A write in
//! one window is the value in all of them at once, and a window created later, as after a reload,
//! reads it. A property is matched by name and keeps its value across a reload only while its
//! type still fits.
//!
//! The link comes before the window's `init`, so an `init` reads the kept values; what it writes
//! to them is every window's value from then on, so an `init` that sets one overwrites the kept
//! value at each reload and in each new per-output window.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    pin::Pin,
    rc::{Rc, Weak},
    time::Duration,
};

use i_slint_compiler::{langtype::Type, native_class::PropertyVisibility};
use i_slint_core::{Property, properties::ChangeTracker};
use slint::{Timer, TimerMode};
use slint_interpreter::{ComponentInstance, Value, json};

/// The globals whose properties are shared, and whether they're saved across restarts.
const GLOBALS: [(&str, bool); 2] = [("State", false), ("Saved", true)];

/// How long after a change `Saved` is written: a slider's drag is one write.
const SAVE_AFTER: Duration = Duration::from_secs(1);

type Common = Pin<Rc<Property<Value>>>;

/// The shared values. Clones share them. UI thread only.
#[derive(Clone)]
pub(crate) struct Shared(Rc<Inner>);

struct Inner {
    /// The common properties, by global and name.
    commons: RefCell<HashMap<(&'static str, String), Common>>,
    /// Watches of `Saved`'s common properties, which start the write.
    savers: RefCell<Vec<ChangeTracker>>,
    /// `Saved`'s values from the file, until a window says their types.
    loaded: RefCell<HashMap<String, serde_json::Value>>,
    file: Option<PathBuf>,
    save: Timer,
    /// Where the file is written, off the UI thread.
    runtime: tokio::runtime::Handle,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("values", &self.0.commons.borrow().len())
            .field("file", &self.0.file)
            .finish_non_exhaustive()
    }
}

impl Shared {
    /// Reads `Saved`'s values from `file` (at startup, on the UI thread), if it exists. A file
    /// that can't be read or parsed is logged and starts empty; the next write replaces it.
    pub(crate) fn new(file: Option<PathBuf>, runtime: tokio::runtime::Handle) -> Self {
        let loaded = file.as_deref().map(load).unwrap_or_default();
        Self(Rc::new(Inner {
            commons: RefCell::default(),
            savers: RefCell::default(),
            loaded: RefCell::new(loaded),
            file,
            save: Timer::default(),
            runtime,
        }))
    }

    /// Links `instance`'s copies of `State` and `Saved` to the common properties, which the
    /// first window starts with its own values (`Saved`'s from the file where it has them).
    pub(crate) fn attach(&self, instance: &ComponentInstance) {
        let definition = instance.definition();
        for (global, saved) in GLOBALS {
            let Some(properties) = definition.global_properties_and_callbacks(global) else {
                continue;
            };
            for (name, (ty, visibility)) in properties {
                if visibility == PropertyVisibility::InOut
                    && !matches!(ty, Type::Callback(_) | Type::Function(_))
                {
                    self.link(instance, global, saved, &name, &ty);
                }
            }
        }
    }

    /// Links `instance`'s copy of `global.name` to the common property. A copy that can't hold the
    /// common value (the config changed its type) is replaced by a common property of the copy's
    /// own value, which the windows after it link to.
    fn link(
        &self,
        instance: &ComponentInstance,
        global: &'static str,
        saved: bool,
        name: &str,
        ty: &Type,
    ) {
        let Some(mine) = instance.global_property_handle(global, name) else {
            return;
        };
        let key = (global, name.to_owned());
        let existing = self.0.commons.borrow().get(&key).cloned();
        if let Some(common) = &existing
            && instance
                .set_global_property(global, name, common.as_ref().get())
                .is_ok()
        {
            Property::link_two_way(mine.as_ref(), common.as_ref());
            return;
        }
        if existing.is_none()
            && saved
            && let Some(loaded) = self.0.loaded.borrow_mut().remove(name)
        {
            match json::value_from_json(ty, &loaded) {
                Ok(value) => {
                    // a value that doesn't fit leaves the copy's own
                    let _kept = instance.set_global_property(global, name, value);
                }
                Err(problem) => {
                    tracing::warn!(property = name, problem, "saved value ignored");
                }
            }
        }
        let Ok(own) = instance.get_global_property(global, name) else {
            return;
        };
        let common = Rc::pin(Property::new(own));
        Property::link_two_way(mine.as_ref(), common.as_ref());
        if saved {
            let tracker = ChangeTracker::default();
            let shared = Rc::downgrade(&self.0);
            tracker.init(
                common.clone(),
                |common| common.as_ref().get(),
                move |_, _| {
                    if let Some(shared) = shared.upgrade() {
                        schedule_save(&shared);
                    }
                },
            );
            self.0.savers.borrow_mut().push(tracker);
        }
        self.0.commons.borrow_mut().insert(key, common);
    }

    /// Writes `Saved` now if a write is pending: at shutdown, when the event loop has ended.
    pub(crate) fn flush(&self) {
        if self.0.save.running() {
            self.0.save.stop();
            if let (Some(file), Some(contents)) = (&self.0.file, saved_json(&self.0)) {
                write(file, &contents);
            }
        }
    }
}

/// Starts the one-second timer that writes `Saved`, unless one runs or there is no file.
fn schedule_save(inner: &Rc<Inner>) {
    if inner.file.is_some() && !inner.save.running() {
        let weak: Weak<Inner> = Rc::downgrade(inner);
        inner
            .save
            .start(TimerMode::SingleShot, SAVE_AFTER, move || {
                if let Some(inner) = weak.upgrade()
                    && let (Some(file), Some(contents)) = (inner.file.clone(), saved_json(&inner))
                {
                    atria_core::spawn_blocking_as(&inner.runtime, "saved", move || {
                        write(&file, &contents);
                    });
                }
            });
    }
}

/// `Saved`'s values as the file's JSON; values JSON can't hold are left out, and so is nothing.
fn saved_json(inner: &Inner) -> Option<String> {
    let mut object = serde_json::Map::new();
    // values from the file no window has claimed yet stay in it
    for (name, value) in inner.loaded.borrow().iter() {
        object.insert(name.clone(), value.clone());
    }
    for ((global, name), common) in inner.commons.borrow().iter() {
        if *global == "Saved"
            && let Ok(value) = json::value_to_json(&common.as_ref().get())
        {
            object.insert(name.clone(), value);
        }
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(object))
        .inspect_err(|error| tracing::error!(%error, "Saved not written"))
        .ok()
}

fn load(file: &Path) -> HashMap<String, serde_json::Value> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(error) => {
            tracing::warn!(file = %file.display(), %error, "Saved not read");
            return HashMap::new();
        }
    };
    if let Ok(serde_json::Value::Object(object)) = serde_json::from_str(&text) {
        object.into_iter().collect()
    } else {
        tracing::warn!(file = %file.display(), "Saved isn't a JSON object, starting empty");
        HashMap::new()
    }
}

/// Replaces `file` with `contents` atomically: a new file in the same directory, renamed over it.
fn write(file: &Path, contents: &str) {
    let written = file
        .parent()
        .ok_or_else(|| std::io::Error::other("no directory"))
        .and_then(|dir| {
            std::fs::create_dir_all(dir)?;
            let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
            std::io::Write::write_all(&mut temporary, contents.as_bytes())?;
            temporary.as_file().sync_all()?;
            temporary.persist(file).map_err(|error| error.error)?;
            Ok(())
        });
    if let Err(error) = written {
        tracing::error!(file = %file.display(), %error, "Saved not written");
    }
}

/// `$XDG_STATE_HOME/atria/saved.json`, with XDG's fallback to `~/.local/state`; `None`
/// without either variable.
pub(crate) fn default_file() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(state.join("atria").join("saved.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::tests::window as test_window;

    const CONFIG: &str = r#"
        import { LayerWindow } from "@atria/lib.slint";
        export global State { in-out property <string> open-panel; in-out property <int> count: 1; }
        export global Saved { in-out property <bool> do-not-disturb; }
        export component Shown inherits LayerWindow {}
    "#;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    fn get(window: &crate::bridge::Window, global: &str, property: &str) -> Value {
        window
            .instance()
            .get_global_property(global, property)
            .unwrap()
    }

    #[test]
    fn a_change_in_one_window_reaches_the_others_and_later_ones() {
        let runtime = runtime();
        let shared = Shared::new(None, runtime.handle().clone());
        let first = test_window(CONFIG);
        let second = test_window(CONFIG);
        shared.attach(first.instance());
        shared.attach(second.instance());

        first
            .instance()
            .set_global_property("State", "open-panel", Value::String("audio".into()))
            .unwrap();
        ChangeTracker::run_change_handlers();
        assert_eq!(
            get(&second, "State", "open-panel"),
            Value::String("audio".into())
        );

        // a window created later, as after a reload, starts with the shared values
        let later = test_window(CONFIG);
        shared.attach(later.instance());
        assert_eq!(
            get(&later, "State", "open-panel"),
            Value::String("audio".into())
        );
        assert_eq!(get(&later, "State", "count"), Value::Number(1.0));
    }

    #[test]
    fn saved_values_are_written_and_read_back() {
        let runtime = runtime();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("atria/saved.json");
        let shared = Shared::new(Some(file.clone()), runtime.handle().clone());
        let window = test_window(CONFIG);
        shared.attach(window.instance());
        window
            .instance()
            .set_global_property("Saved", "do-not-disturb", Value::Bool(true))
            .unwrap();
        ChangeTracker::run_change_handlers();
        shared.flush();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written, serde_json::json!({ "do-not-disturb": true }));

        // the next start, with a window per output
        let shared = Shared::new(Some(file), runtime.handle().clone());
        let first = test_window(CONFIG);
        let second = test_window(CONFIG);
        shared.attach(first.instance());
        shared.attach(second.instance());
        assert_eq!(get(&first, "Saved", "do-not-disturb"), Value::Bool(true));
        assert_eq!(get(&second, "Saved", "do-not-disturb"), Value::Bool(true));
    }

    #[test]
    fn a_saved_value_of_another_type_is_ignored() {
        let runtime = runtime();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("saved.json");
        std::fs::write(&file, r#"{ "do-not-disturb": "yes" }"#).unwrap();
        let shared = Shared::new(Some(file), runtime.handle().clone());
        let window = test_window(CONFIG);
        shared.attach(window.instance());
        assert_eq!(get(&window, "Saved", "do-not-disturb"), Value::Bool(false));
    }

    #[test]
    fn hidden_windows_still_follow_the_shared_globals() {
        let runtime = runtime();
        let shared = Shared::new(None, runtime.handle().clone());
        let config = CONFIG.replace(
            "Shown inherits LayerWindow {}",
            "Shown inherits LayerWindow { starts-hidden: true; }",
        );
        let bar = test_window(CONFIG);
        let panel = test_window(&config);
        shared.attach(bar.instance());
        shared.attach(panel.instance());

        bar.instance()
            .set_global_property("State", "open-panel", Value::String("audio".into()))
            .unwrap();
        ChangeTracker::run_change_handlers();
        assert_eq!(
            get(&panel, "State", "open-panel"),
            Value::String("audio".into())
        );
    }

    #[test]
    fn a_reload_keeps_a_value_while_its_type_fits() {
        let runtime = runtime();
        let shared = Shared::new(None, runtime.handle().clone());
        let old = test_window(CONFIG);
        shared.attach(old.instance());
        old.instance()
            .set_global_property("State", "open-panel", Value::String("audio".into()))
            .unwrap();
        old.instance()
            .set_global_property("State", "count", Value::Number(7.0))
            .unwrap();
        ChangeTracker::run_change_handlers();

        let retyped = CONFIG
            .replace("<int> count: 1", "<string> count: \"x\"")
            .replace(
                "<bool> do-not-disturb",
                "<bool> do-not-disturb; in-out property <int> extra",
            );
        let new = test_window(&retyped);
        shared.attach(new.instance());
        assert_eq!(
            get(&new, "State", "open-panel"),
            Value::String("audio".into())
        );
        assert_eq!(
            get(&new, "State", "count"),
            Value::String("x".into()),
            "a value of another type is replaced by the new default"
        );
        // the window of the old config still follows where the type fits
        old.instance()
            .set_global_property("State", "open-panel", Value::String("net".into()))
            .unwrap();
        ChangeTracker::run_change_handlers();
        assert_eq!(
            get(&new, "State", "open-panel"),
            Value::String("net".into())
        );
    }

    #[test]
    fn init_reads_the_kept_values_and_what_it_writes_is_every_windows() {
        const INIT: &str = r#"
            import { LayerWindow } from "@atria/lib.slint";
            export global State { in-out property <int> opened; }
            export global Saved { in-out property <string> last-tab; }
            export component Shown inherits LayerWindow {
                out property <string> tab;
                init => {
                    root.tab = Saved.last-tab;
                    State.opened += 1;
                }
            }
        "#;
        let runtime = runtime();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("saved.json");
        std::fs::write(&file, r#"{ "last-tab": "network" }"#).unwrap();
        let shared = Shared::new(Some(file), runtime.handle().clone());
        let first = crate::bridge::tests::sharing(INIT, &shared);
        assert_eq!(
            first.instance().get_property("tab").unwrap(),
            Value::String("network".into())
        );
        let second = crate::bridge::tests::sharing(INIT, &shared);
        assert_eq!(get(&first, "State", "opened"), Value::Number(2.0));
        assert_eq!(get(&second, "State", "opened"), Value::Number(2.0));
    }

    #[test]
    fn the_configs_other_globals_stay_each_windows_own() {
        const OWN: &str = r#"
            import { LayerWindow } from "@atria/lib.slint";
            export global Folds { in-out property <int> fold; }
            export component Shown inherits LayerWindow {}
        "#;
        let runtime = runtime();
        let shared = Shared::new(None, runtime.handle().clone());
        let first = test_window(OWN);
        let second = test_window(OWN);
        shared.attach(first.instance());
        shared.attach(second.instance());
        first
            .instance()
            .set_global_property("Folds", "fold", Value::Number(3.0))
            .unwrap();
        ChangeTracker::run_change_handlers();
        assert_eq!(get(&second, "Folds", "fold"), Value::Number(0.0));
    }
}
