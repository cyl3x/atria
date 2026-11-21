//! What a global's view shows, by property name, without a window.

use std::any::Any;
use std::collections::BTreeMap;

use atria_core::definition::{GlobalDef, Shown, Value};

/// What a view writes into a window, by property name. A list is a [`Value::List`] of its rows.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Properties(BTreeMap<&'static str, Value>);

impl Properties {
    /// What `global` shows for `state` (`None`: before the first state, and while the service is
    /// unavailable), without the availability the runtime adds.
    #[must_use]
    pub fn of(global: &GlobalDef, state: Option<&dyn Any>) -> Self {
        let mut properties = BTreeMap::new();
        global.show(state, &mut Shown::default(), &mut |index, value| {
            if let Some(property) = global.properties.get(index) {
                properties.insert(property.name, value);
            }
        });
        Self(properties)
    }

    /// The value of `property`, `None` when nothing was written to it.
    #[must_use]
    pub fn get(&self, property: &str) -> Option<&Value> {
        self.0.get(property)
    }

    /// The names written, in alphabetical order.
    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0.keys().copied()
    }
}
