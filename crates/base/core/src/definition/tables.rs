//! [`Tables`]: what the runtime looks up across every service's definition, by name.

use std::borrow::Cow;
use std::fmt;

use super::{Definition, GlobalDef, Needed};

/// An activity's element, as the runtime finds it by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Element {
    /// The element's name.
    pub name: &'static str,
    /// The global it starts and asks.
    ///
    /// Importing only the element must start its service, and its name says nothing reliable
    /// about the global's (`NotificationServer` is `Notifications`').
    pub global: &'static str,
    /// Whether it is placed only in `Logic` windows.
    pub logic_only: bool,
}

/// The runtime's lookups across the definitions of every service.
///
/// They map element to global, event handler to global, global to service, and list the globals it
/// runs though nothing references them. Every name is unique across them, or [`Tables::new`]
/// refuses them.
#[derive(Debug, Clone, Default)]
pub struct Tables {
    globals: Vec<(&'static str, &'static str)>,
    elements: Vec<Element>,
    events: Vec<(String, &'static str)>,
    needed: Vec<(&'static str, Needed)>,
}

/// A name declared twice, which one library can't hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Duplicate {
    /// The name.
    pub name: String,
    /// What declares it first: the service of a global, the global of anything else.
    pub first: &'static str,
    /// What declares it again.
    pub second: &'static str,
}

impl fmt::Display for Duplicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.first == self.second {
            write!(f, "`{}` declares `{}` twice", self.first, self.name)
        } else {
            write!(
                f,
                "`{}` is declared by both `{}` and `{}`",
                self.name, self.first, self.second
            )
        }
    }
}

impl std::error::Error for Duplicate {}

/// The names a global declares inside itself, which must differ from each other.
fn members(global: &GlobalDef) -> impl Iterator<Item = &str> {
    global
        .properties
        .iter()
        .map(|property| property.name)
        .chain(global.actions.iter().map(|action| action.name))
        .chain(global.rates.iter().map(|rate| rate.name))
        .chain(global.functions.iter().map(|function| function.name))
        .chain(global.queries.iter().map(|query| query.name))
        .chain(global.activities.iter().map(|activity| activity.callback))
}

impl Tables {
    /// The tables of `definitions`.
    ///
    /// # Errors
    ///
    /// When two globals have the same name or file, two exports (types, elements) or two event
    /// handlers share a name, a global declares one member name twice, or a service two
    /// internal actions of one name or an action two handlers. Each global declares its own
    /// types, so two globals can't share one.
    pub fn new<'a>(
        definitions: impl IntoIterator<Item = &'a Definition>,
    ) -> Result<Self, Duplicate> {
        let mut tables = Self::default();
        let mut exports: Vec<(Cow<'static, str>, &'static str)> = Vec::new();
        let mut files: Vec<(String, &'static str)> = Vec::new();
        for definition in definitions {
            if let Some(name) = definition.twice.first() {
                return Err(Duplicate {
                    name: (*name).to_owned(),
                    first: definition.service,
                    second: definition.service,
                });
            }
            let mut internal: Vec<&str> = Vec::new();
            for action in &definition.internal {
                if internal.contains(&action.name) {
                    return Err(Duplicate {
                        name: action.name.to_owned(),
                        first: definition.service,
                        second: definition.service,
                    });
                }
                internal.push(action.name);
            }
            for global in &definition.globals {
                if let Some(first) = tables.service(global.name) {
                    return Err(Duplicate {
                        name: global.name.to_owned(),
                        first,
                        second: definition.service,
                    });
                }
                let mut own: Vec<&str> = Vec::new();
                for member in members(global) {
                    if own.contains(&member) {
                        return Err(Duplicate {
                            name: member.to_owned(),
                            first: global.name,
                            second: global.name,
                        });
                    }
                    own.push(member);
                }
                let file = global.file();
                if let Some((_, first)) = files.iter().find(|(known, _)| *known == file) {
                    return Err(Duplicate {
                        name: file,
                        first,
                        second: global.name,
                    });
                }
                files.push((file, global.name));
                for name in global.exports() {
                    if let Some((_, first)) = exports.iter().find(|(known, _)| *known == name) {
                        return Err(Duplicate {
                            name: name.to_string(),
                            first,
                            second: global.name,
                        });
                    }
                    exports.push((name, global.name));
                }
                for event in &global.events {
                    if let Some((_, first)) = tables
                        .events
                        .iter()
                        .find(|(known, _)| *known == event.callback)
                    {
                        return Err(Duplicate {
                            name: event.callback.clone(),
                            first,
                            second: global.name,
                        });
                    }
                    tables.events.push((event.callback.clone(), global.name));
                }
                tables.globals.push((global.name, definition.service));
                tables
                    .elements
                    .extend(global.activities.iter().map(|activity| Element {
                        name: activity.element,
                        global: global.name,
                        logic_only: activity.logic_only,
                    }));
                if global.needed != Needed::ByReference {
                    tables.needed.push((global.name, global.needed));
                }
            }
        }
        Ok(tables)
    }

    /// The service behind `global`; `None` for a name no definition declares.
    pub fn service(&self, global: &str) -> Option<&'static str> {
        self.globals
            .iter()
            .find_map(|(known, service)| (*known == global).then_some(*service))
    }

    /// The element called `name`; `None` for a name no definition declares.
    pub fn element(&self, name: &str) -> Option<Element> {
        self.elements
            .iter()
            .find(|element| element.name == name)
            .copied()
    }

    /// The global whose event calls the handler `callback`; `None` for a name no definition
    /// declares.
    pub fn event(&self, callback: &str) -> Option<&'static str> {
        self.events
            .iter()
            .find_map(|(known, global)| (known == callback).then_some(*global))
    }

    /// Every global, with its service.
    pub fn globals(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        self.globals.iter().copied()
    }

    /// The globals the runtime runs whatever the config references, and when.
    pub fn needed(&self) -> impl Iterator<Item = (&'static str, Needed)> + '_ {
        self.needed.iter().copied()
    }
}
