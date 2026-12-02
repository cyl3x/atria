//! The framework's [`ShellWindow`] for a [`Window`]: placement, events, settings and the IPC
//! handlers over the component instance.

use std::collections::BTreeSet;
use std::rc::Rc;

use atria_core::Place;
use atria_framework::{Costs, Placement, Settings, ShellWindow, WindowRole};
use atria_ipc::{ErrorCode, Handler, Refusal};
use atria_wayland::{InputKind, KeyLocks, KeyModifiers, Output};
use i_slint_core::properties::ChangeTracker;
use slint::ComponentHandle;
use slint_interpreter::Value;

use super::{
    HIDDEN, SHOWN, Window, fill_screen, global_bool,
    handlers::{arguments, text},
    is_focused,
    placement::{read_placement, whole_pixels},
    set_global,
    settings::{from_toml, pascal_case, same_name},
};

impl ShellWindow for Window {
    fn window(&self) -> &slint::Window {
        self.instance.window()
    }

    fn placement(&self) -> Placement {
        // LayerWindow's `changed` handlers copy what changed into the Placement global
        ChangeTracker::run_change_handlers();
        read_placement(&self.instance).unwrap_or_else(|| self.placement.clone())
    }

    fn set_output(&self, output: &Output) {
        self.per_output.set(true);
        fill_screen(
            &self.instance,
            output,
            is_focused(&self.context, &output.name),
        );
    }

    fn shown(&self) -> bool {
        self.shown.get()
    }

    fn set_shown(&self, shown: bool) {
        self.shown.set(shown);
        if shown {
            self.focus(true);
        }
        set_global(&self.instance, "Surface", "shown", Value::Bool(shown));
        // a hidden window counts nothing at once; a shown one counts after its first frame,
        // which rebuilds what changed while it was hidden
        self.uses.set_counting(shown);
        if shown && !self.mapped.replace(true) {
            self.event(SHOWN);
        }
        if !shown {
            self.set_visible(false);
            return;
        }
        // a window that stays mapped (an unlock, an output powered on) draws no frame by itself,
        // and what it counts and `visible` wait for one
        if let Some(redraw) = &*self.redraw.borrow() {
            redraw(self.instance.window());
        }
        if global_bool(&self.instance, "Surface", "visible") {
            return;
        }
        // the window's first frame draws `visible` false, so that its animation plays
        let epoch = self.restart_visibility();
        let weak = self.instance.as_weak();
        let current = Rc::clone(&self.visibility);
        let uses = Rc::clone(&self.uses);
        let takes_input = self.wanted.input;
        let redraw = self.redraw.borrow().clone();
        let turn_true: Box<dyn FnOnce()> = Box::new(move || {
            if current.get() != epoch {
                return;
            }
            let Some(instance) = weak.upgrade() else {
                return;
            };
            set_global(&instance, "Surface", "visible", Value::Bool(true));
            // what a hold counted waits for a frame drawn with `visible` true, and the input
            // regions of a window wait for it too
            if (uses.handing_over() || takes_input)
                && let Some(redraw) = &redraw
            {
                redraw(instance.window());
            }
        });
        match &*self.after_frame.borrow() {
            Some(after_frame) => after_frame(self.instance.window(), turn_true),
            None => turn_true(),
        }
    }

    fn set_argument(&self, argument: &str) {
        set_global(
            &self.instance,
            "Surface",
            "argument",
            Value::String(argument.into()),
        );
    }

    fn unmapped(&self) {
        if self.mapped.replace(false) {
            self.event(HIDDEN);
            // what the window drew and showed is freed by now, or a moment later
            crate::heap::release_freed_soon();
        }
    }

    fn title(&self) -> Option<String> {
        if !matches!(self.placement.role, WindowRole::Normal { .. }) {
            return None;
        }
        let inner = i_slint_core::window::WindowInner::from_pub(self.instance.window());
        let item = inner.window_item()?;
        Some(item.as_pin_ref().title().to_string())
    }

    fn preferred_size(&self) -> Option<(u32, u32)> {
        use i_slint_core::{item_tree::ItemTreeRc, layout::Orientation};
        let inner = i_slint_core::window::WindowInner::from_pub(self.instance.window());
        let component = inner.try_component()?;
        let component = ItemTreeRc::borrow_pin(&component);
        let preferred = |orientation| {
            let size = component
                .as_ref()
                .layout_info(orientation)
                .preferred_bounded();
            // a window of no size has no strip to make
            (size.is_finite() && size > 0.0).then(|| whole_pixels(f64::from(size)))
        };
        let width = preferred(Orientation::Horizontal)?;
        let height = preferred(Orientation::Vertical)?;
        Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
    }

    fn shown_while(&self) -> Option<bool> {
        self.shown_while.as_ref()?;
        Some(global_bool(&self.instance, "Placement", "shown-while"))
    }

    fn set_visible(&self, visible: bool) {
        if !visible && let Some(navigator) = &*self.navigation.borrow() {
            navigator.clear();
        }
        self.focus(visible);
        self.restart_visibility();
        set_global(&self.instance, "Surface", "visible", Value::Bool(visible));
    }

    fn set_keyboard(&self, locks: KeyLocks, modifiers: KeyModifiers, touch: Option<InputKind>) {
        set_global(
            &self.instance,
            "Keyboard",
            "caps-lock",
            Value::Bool(locks.caps_lock),
        );
        set_global(
            &self.instance,
            "Keyboard",
            "num-lock",
            Value::Bool(locks.num_lock),
        );
        let held = |name: &str, held: bool| (name.to_owned(), Value::Bool(held));
        set_global(
            &self.instance,
            "Keyboard",
            "modifiers",
            Value::Struct(
                [
                    held("alt", modifiers.alt),
                    held("control", modifiers.control),
                    held("shift", modifiers.shift),
                    held("meta", modifiers.meta),
                ]
                .into_iter()
                .collect(),
            ),
        );
        set_global(
            &self.instance,
            "Keyboard",
            "touch-typing",
            Value::Bool(touch.is_some()),
        );
        if let Some(kind) = touch {
            let name = match kind {
                InputKind::Text => "text",
                InputKind::Password => "password",
                InputKind::Number => "number",
                InputKind::Decimal => "decimal",
            };
            set_global(
                &self.instance,
                "Keyboard",
                "input-type",
                Value::EnumerationValue("InputType".into(), name.into()),
            );
        }
    }

    fn set_settings(&self, settings: &Settings) -> Vec<(Option<Place>, String)> {
        let exported: Vec<String> = self.instance.definition().globals().collect();
        let settings_exported = exported.iter().any(|global| global == "Settings");
        let mut problems = Vec::new();
        let mut set = BTreeSet::new();
        let mut filled = BTreeSet::new();
        let mut reported_missing = false;
        problems.extend(unknown_runtime_keys(settings));
        for (key, setting) in settings.iter() {
            let position = Some(setting.position);
            // never the config's: the runtime's lock settings moved under `atria`
            if key == "lock"
                && matches!(&setting.value, toml::Value::Table(table) if table.contains_key("methods"))
            {
                problems.push((
                    position,
                    "`[lock.methods]` moved to `[atria.lock.methods]`: the runtime's settings live under `[atria]`".into(),
                ));
                continue;
            }
            let property = self
                .settings
                .iter()
                .find(|property| same_name(&property.name, key));
            let Some(property) = property else {
                let table = match &setting.value {
                    toml::Value::Table(table) => Some(table),
                    _ => None,
                };
                let named = pascal_case(key);
                let global = exported.iter().find(|global| same_name(global, &named));
                let message = match (table, global) {
                    (Some(table), Some(global)) => {
                        let messages = self.fill_global(global, key, table, &mut filled);
                        problems.extend(messages.into_iter().map(|message| (position, message)));
                        continue;
                    }
                    (Some(_), None) if settings_exported => format!(
                        "`Settings` has no property `{key}`, and the config exports no global `{named}` for the table to fill: shell.slint must export a global that a table fills"
                    ),
                    (Some(_), None) => format!(
                        "the config exports no global `{named}` for the table `{key}` to fill: shell.slint must export the global a table fills, and `Settings` for plain values"
                    ),
                    (None, _) if settings_exported => {
                        format!("`Settings` has no property `{key}`")
                    }
                    (None, _) if reported_missing => continue,
                    (None, _) => {
                        reported_missing = true;
                        "the config exports no `Settings` global for these values".into()
                    }
                };
                problems.push((position, message));
                continue;
            };
            let mut messages = Vec::new();
            let value = from_toml(
                &setting.value,
                &property.ty,
                &property.default,
                key,
                &mut messages,
            );
            // a table with a wrong field still applies its other fields
            if let Some(value) = value {
                match self
                    .instance
                    .set_global_property("Settings", &property.name, value)
                {
                    Ok(()) => {
                        set.insert(property.name.clone());
                    }
                    Err(error) => messages.push(format!("`{key}`: {error}")),
                }
            }
            problems.extend(messages.into_iter().map(|message| (position, message)));
        }
        // what an earlier file set and this one doesn't goes back to its value from before any
        // file; a property no file set keeps its binding, which a write would end
        let earlier = std::mem::replace(&mut *self.set_settings.borrow_mut(), set);
        for property in &self.settings {
            if earlier.contains(&property.name)
                && !self.set_settings.borrow().contains(&property.name)
            {
                set_global(
                    &self.instance,
                    "Settings",
                    &property.name,
                    property.default.clone(),
                );
            }
        }
        for ((global, property), default) in &*self.filled.borrow() {
            if !filled.contains(&(global.clone(), property.clone())) {
                set_global(&self.instance, global, property, default.clone());
            }
        }
        problems
    }

    fn call(&self, name: &str, args: &[String]) -> Option<Result<String, Refusal>> {
        let at = self
            .handlers
            .binary_search_by(|handler| handler.name.as_str().cmp(name))
            .ok()?;
        let handler = self.handlers.get(at)?;
        Some(arguments(handler, args).and_then(|args| {
            self.instance
                .invoke(name, &args)
                .map(text)
                .map_err(|error| {
                    Refusal::new(ErrorCode::HandlerFailed, format!("`{name}`: {error}"))
                })
        }))
    }

    fn handlers(&self) -> Vec<Handler> {
        self.handlers
            .iter()
            .filter(|handler| !self.context.events.contains(&handler.name))
            .cloned()
            .collect()
    }

    fn declares(&self, name: &str) -> bool {
        self.handlers
            .binary_search_by(|handler| handler.name.as_str().cmp(name))
            .is_ok()
    }

    fn costs(&self) -> Costs {
        let services = &self.context.services;
        Costs {
            creation_heap: self.creation.heap,
            creation_rss: self.creation.rss,
            demand: self
                .uses
                .uses
                .iter()
                .flat_map(|usage| usage.demand(&|property| services.property_name(property)))
                .collect(),
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// One problem for each key under `[atria]` that the runtime doesn't read.
fn unknown_runtime_keys(settings: &Settings) -> Vec<(Option<Place>, String)> {
    let Some((position, keys)) = settings.unknown_runtime_keys() else {
        return Vec::new();
    };
    let known = atria_framework::RUNTIME_TABLES.join(", ");
    keys.into_iter()
        .map(|key| {
            let message =
                format!("`atria.{key}` is not a runtime setting: the runtime reads {known}");
            (Some(position), message)
        })
        .collect()
}
