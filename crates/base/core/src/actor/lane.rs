//! What calls and tasks are ordered by: any hashable value, compared by type and value.

use std::any::Any;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// A lane: the value a call ([`Ctx::spawn_in`](super::Ctx::spawn_in)) or a task
/// ([`Ctx::task_in`](super::Ctx::task_in)) is ordered by. Two lanes are the same when their values
/// are of one type and equal.
#[derive(Clone)]
pub(super) struct Lane(Rc<dyn Erased>);

trait Erased {
    fn as_any(&self) -> &dyn Any;
    fn same(&self, other: &dyn Any) -> bool;
    fn hash_into(&self, state: &mut dyn Hasher);
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result;
}

impl<T: Hash + Eq + fmt::Debug + 'static> Erased for T {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn same(&self, other: &dyn Any) -> bool {
        other.downcast_ref::<T>().is_some_and(|other| other == self)
    }

    fn hash_into(&self, mut state: &mut dyn Hasher) {
        std::any::TypeId::of::<T>().hash(&mut state);
        self.hash(&mut state);
    }

    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl Lane {
    pub(super) fn of<T: Hash + Eq + fmt::Debug + 'static>(value: T) -> Self {
        Self(Rc::new(value))
    }
}

impl PartialEq for Lane {
    fn eq(&self, other: &Self) -> bool {
        self.0.same(other.0.as_any())
    }
}

impl Eq for Lane {}

impl Hash for Lane {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash_into(state);
    }
}

impl fmt::Debug for Lane {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.show(f)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn lanes_of_one_type_and_value_are_the_same() {
        let lanes: HashSet<Lane> = [
            Lane::of("a"),
            Lane::of("a"),
            Lane::of(String::from("a")),
            Lane::of(1_u32),
            Lane::of(1_u64),
            Lane::of(()),
            Lane::of(()),
        ]
        .into_iter()
        .collect();
        assert_eq!(lanes.len(), 5);
    }
}
