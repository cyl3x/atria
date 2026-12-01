//! The services a shell can run: each registered with its config, as
//! [`ShellBuilder::service`](crate::ShellBuilder::service) adds it, with its definition and what
//! starts it on the services thread. The built-in services go through the same call.

use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use atria_core::definition::{Definition, Service};
use atria_core::runtime::{Attempts, Duplicate, Tables};

use crate::library::Library;
use crate::services::{Live, Tell, live};

/// Starts a registered service on the services thread; its updates go to the [`Tell`].
type Start = Box<
    dyn Fn(
        &atria_core::runtime::Services,
        Tell,
        Arc<Attempts>,
    ) -> Result<Box<dyn Live>, atria_core::Error>,
>;

/// One registered service.
pub(crate) struct Registered {
    /// What it declares.
    pub(crate) definition: Rc<Definition>,
    start: Start,
}

impl Registered {
    /// Starts it, its updates going to `tell`.
    ///
    /// # Errors
    ///
    /// When the services thread has ended.
    pub(crate) fn start(
        &self,
        services: &atria_core::runtime::Services,
        tell: Tell,
        attempts: Arc<Attempts>,
    ) -> Result<Box<dyn Live>, atria_core::Error> {
        (self.start)(services, tell, attempts)
    }
}

/// The registered services, in registration order, and the tables across their definitions.
#[derive(Default)]
pub(crate) struct Registry {
    services: Vec<Registered>,
    tables: Tables,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self
            .services
            .iter()
            .map(|service| service.definition.service)
            .collect();
        f.debug_struct("Registry")
            .field("services", &names)
            .finish_non_exhaustive()
    }
}

impl Registry {
    /// Registers `S` with `config`, which each start of the service gets a copy of.
    ///
    /// # Errors
    ///
    /// When a name of its definition is declared already ([`Tables::new`]); nothing is
    /// registered then.
    pub(crate) fn add<S: Service>(&mut self, config: S::Config) -> Result<(), Duplicate>
    where
        S::Config: Clone,
    {
        self.add_with::<S>(config, S::definition())
    }

    /// Registers `S` with `config` and `definition`, which is `S::definition()` less some of
    /// its globals.
    ///
    /// # Errors
    ///
    /// As [`add`](Self::add).
    pub(crate) fn add_with<S: Service>(
        &mut self,
        config: S::Config,
        definition: Definition,
    ) -> Result<(), Duplicate>
    where
        S::Config: Clone,
    {
        let definition = Rc::new(definition);
        let tables = Tables::new(
            self.services
                .iter()
                .map(|service| &*service.definition)
                .chain([&*definition]),
        )?;
        self.tables = tables;
        self.services.push(Registered {
            definition,
            start: Box::new(move |services, tell, attempts| {
                live::start::<S>(services, config.clone(), tell, attempts)
            }),
        });
        Ok(())
    }

    /// Registers `S` with `config` in place of the one registered under its name, which keeps its
    /// place; added when none is.
    ///
    /// # Errors
    ///
    /// As [`add`](Self::add), when none is registered.
    pub(crate) fn replace<S: Service>(&mut self, config: S::Config) -> Result<(), Duplicate>
    where
        S::Config: Clone,
    {
        let definition = Rc::new(S::definition());
        match self
            .services
            .iter_mut()
            .find(|service| service.definition.service == definition.service)
        {
            Some(slot) => {
                // the globals the slot left out (`Compositor` of a service beside the serving
                // one) stay out
                *slot = Registered {
                    definition: Rc::clone(&slot.definition),
                    start: Box::new(move |services, tell, attempts| {
                        live::start::<S>(services, config.clone(), tell, attempts)
                    }),
                };
                Ok(())
            }
            None => self.add::<S>(config),
        }
    }

    /// The lookups across every definition.
    pub(crate) fn tables(&self) -> &Tables {
        &self.tables
    }

    /// The service at `index`; `None` past the last.
    pub(crate) fn get(&self, index: usize) -> Option<&Registered> {
        self.services.get(index)
    }

    /// How many services are registered.
    pub(crate) fn len(&self) -> usize {
        self.services.len()
    }

    /// The index of the service called `name` ([`Actor::NAME`](atria_core::actor::Actor::NAME));
    /// `None` when none is registered under it.
    pub(crate) fn index(&self, name: &str) -> Option<usize> {
        self.services
            .iter()
            .position(|service| service.definition.service == name)
    }

    /// The index of the service behind `global`; `None` for a global no definition declares.
    pub(crate) fn service_of(&self, global: &str) -> Option<usize> {
        self.index(self.tables.service(global)?)
    }

    /// Every definition, in registration order.
    pub(crate) fn definitions(&self) -> impl Iterator<Item = &Definition> {
        self.services.iter().map(|service| &*service.definition)
    }

    /// The library the definitions make.
    pub(crate) fn library(&self) -> Library {
        Library::new(self.definitions())
    }
}

#[cfg(test)]
mod tests {
    use atria_core::actor::ActionKind;

    use crate::Shell;

    #[test]
    fn every_registered_action_has_a_kind_and_its_doc_says_it() {
        let shell = Shell::builder().build().unwrap();
        let mut seen = 0;
        for definition in shell.registry.definitions() {
            for global in &definition.globals {
                let source = global.slint();
                for action in &global.actions {
                    let says = match action.kind {
                        ActionKind::Setter => "A setter",
                        ActionKind::Command { .. } => "A command.",
                    };
                    let doc = source
                        .lines()
                        .filter(|line| line.trim_start().starts_with("///"))
                        .collect::<Vec<_>>();
                    assert!(
                        doc.iter().any(|line| line.contains(says)),
                        "{}.{} says nothing of its kind",
                        global.name,
                        action.name
                    );
                    if action.kind == ActionKind::Setter {
                        assert!(
                            action.arguments.len() > action.target.len(),
                            "{}.{} has no value to set",
                            global.name,
                            action.name
                        );
                    }
                    seen += 1;
                }
            }
        }
        assert!(seen > 100, "only {seen} actions found");
    }
}
