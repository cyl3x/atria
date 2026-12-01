//! Service globals as one value each: every property a service fills has one common property,
//! and each window's copy is linked to it with `Property::link_two_way` when the window is
//! created. A publish converts and sets a value once, whatever the number of windows, and a
//! window that is hidden, or created later, reads the current value like any other.
//!
//! The globals no service fills (`Settings`, `Keyboard`, `Surface`, `Screen`, `Placement`) and the
//! config's other globals aren't linked here, so each window keeps its own copy of those. `State`
//! and `Saved` are linked by `shared`, and the properties a script program fills by
//! [`Linked::attach_where`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::pin::Pin;
use std::rc::Rc;

use atria_core::definition::{ListDef, PropertyDef, Value};
use atria_framework::models::sync_rows;
use i_slint_compiler::{langtype::Type, native_class::PropertyVisibility};
use i_slint_core::Property;
use slint::{ModelRc, VecModel};
use slint_interpreter::ComponentInstance;

use super::convert::to_slint;
use crate::bridge::{field, same};

/// A common property, which every window's copy is linked to.
pub(crate) type Common = Pin<Rc<Property<slint_interpreter::Value>>>;

type Models = HashMap<(&'static str, &'static str), Rc<VecModel<slint_interpreter::Value>>>;

/// The common properties, by global and property name, and the models behind their lists.
#[derive(Default)]
pub(crate) struct Linked {
    properties: RefCell<HashMap<&'static str, HashMap<String, Common>>>,
    lists: RefCell<Models>,
    /// The models of lists nested in values, by path: the global, the property, then fields and
    /// row positions. Handing the same model to every publish keeps a struct that holds it equal
    /// while the list is unchanged, and a `for` over it keeps its rows.
    nested: RefCell<HashMap<String, Rc<VecModel<slint_interpreter::Value>>>>,
}

impl Linked {
    /// Whether a window has linked `global`.
    pub(crate) fn has(&self, global: &str) -> bool {
        self.properties.borrow().contains_key(global)
    }

    /// Links `instance`'s copy of `global` to the common properties, which start as the copy's
    /// own default the first time. Returns whether a common property was created: the service's
    /// state is to be written into it then.
    pub(crate) fn attach(&self, global: &'static str, instance: &ComponentInstance) -> bool {
        let created = self.attach_where(global, instance, |_| true);
        // a global with no property is linked all the same, as the first window that has it:
        // its functions over the state are shown the state
        let mut store = self.properties.borrow_mut();
        if instance
            .definition()
            .global_properties_and_callbacks(global)
            .is_some()
            && !store.contains_key(global)
        {
            store.insert(global, HashMap::new());
            return true;
        }
        created
    }

    /// [`attach`](Self::attach) for the properties whose name `keep` takes: a script global's
    /// wishes are each window's own.
    pub(crate) fn attach_where(
        &self,
        global: &'static str,
        instance: &ComponentInstance,
        keep: impl Fn(&str) -> bool,
    ) -> bool {
        let definition = instance.definition();
        let Some(properties) = definition.global_properties_and_callbacks(global) else {
            return false;
        };
        let mut store = self.properties.borrow_mut();
        let mut created = false;
        for (name, (ty, visibility)) in properties {
            if matches!(ty, Type::Callback(_) | Type::Function(_))
                || !matches!(
                    visibility,
                    PropertyVisibility::Input | PropertyVisibility::InOut
                )
                || !keep(&name)
            {
                continue;
            }
            let Some(mine) = instance.global_property_handle(global, &name) else {
                continue;
            };
            let commons = store.entry(global).or_default();
            let common = commons.entry(name.clone()).or_insert_with(|| {
                created = true;
                let initial = instance
                    .get_global_property(global, &name)
                    .unwrap_or(slint_interpreter::Value::Void);
                Rc::pin(Property::new(initial))
            });
            Property::link_two_way(mine.as_ref(), common.as_ref());
        }
        created
    }

    /// The common property `global.property`, once a window has the global.
    pub(crate) fn common(&self, global: &str, property: &str) -> Option<Common> {
        self.properties
            .borrow()
            .get(global)
            .and_then(|commons| commons.get(property))
            .cloned()
    }

    /// Sets `global`'s property `property` to `value`: a list brought in line with its rows in
    /// place, by its [`ListDef`]; anything else converted, its nested lists kept in place. A
    /// property no window has is skipped.
    pub(crate) fn set(&self, global: &'static str, property: &PropertyDef, value: &Value) {
        let Some(common) = self.common(global, property.name) else {
            return;
        };
        if let (Some(list), Value::List(rows)) = (property.list, value) {
            let model = self.list(global, property.name, &common);
            let rows: Vec<_> = rows.iter().map(|row| to_slint(row, None)).collect();
            match list {
                ListDef::Keyed(key) => {
                    sync_rows(&model, &rows, |row| field(row, key).cloned(), same);
                }
                ListDef::ByPosition => sync_rows(&model, &rows, |_| (), same),
                ListDef::Items => sync_rows(&model, &rows, Clone::clone, same),
            }
            return;
        }
        let mut path = String::new();
        path.extend([global, ".", property.name]);
        common
            .as_ref()
            .set(to_slint(value, Some((self, &mut path))));
    }

    /// The model behind the list `global.property`, put there on first use.
    fn list(
        &self,
        global: &'static str,
        property: &'static str,
        common: &Common,
    ) -> Rc<VecModel<slint_interpreter::Value>> {
        let existing = self.lists.borrow().get(&(global, property)).cloned();
        if let Some(model) = existing {
            return model;
        }
        let model = Rc::new(VecModel::default());
        common
            .as_ref()
            .set(slint_interpreter::Value::Model(ModelRc::from(Rc::clone(
                &model,
            ))));
        self.lists
            .borrow_mut()
            .insert((global, property), Rc::clone(&model));
        model
    }

    /// The model for the list at `path` in a converted value, put there on first use.
    pub(crate) fn nested_list(&self, path: &str) -> Rc<VecModel<slint_interpreter::Value>> {
        let existing = self.nested.borrow().get(path).cloned();
        existing.unwrap_or_else(|| {
            let model = Rc::new(VecModel::default());
            self.nested
                .borrow_mut()
                .insert(path.to_owned(), Rc::clone(&model));
            model
        })
    }
}
