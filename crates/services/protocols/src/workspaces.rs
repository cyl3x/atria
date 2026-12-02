//! The workspaces and groups `ext-workspace-v1` announces, joined into one list. Plain data keyed
//! by the protocol objects' ids, so it is tested without a compositor.

use crate::state::{Workspace, WorkspaceId};
use crate::toplevels::OutputNames;

/// `ext_workspace_handle_v1.state`'s bits.
const ACTIVE: u32 = 1;
const URGENT: u32 = 2;
const HIDDEN: u32 = 4;

#[derive(Debug)]
struct Entry<K> {
    key: K,
    id: Option<String>,
    /// What the workspace is known by until the protocol gives it an id: the names aren't
    /// unique, so none stands in for it.
    made_up: String,
    name: String,
    state: u32,
    coordinates: Vec<u32>,
}

#[derive(Debug)]
struct Group<K> {
    key: K,
    outputs: Vec<u32>,
    workspaces: Vec<K>,
}

#[derive(Debug)]
pub(crate) struct Book<K> {
    workspaces: Vec<Entry<K>>,
    groups: Vec<Group<K>>,
    next: u64,
}

impl<K> Default for Book<K> {
    fn default() -> Self {
        Self {
            workspaces: Vec::new(),
            groups: Vec::new(),
            next: 0,
        }
    }
}

impl<K: Clone + PartialEq> Book<K> {
    pub(crate) fn workspace_added(&mut self, key: K) {
        self.next = self.next.saturating_add(1);
        self.workspaces.push(Entry {
            key,
            id: None,
            made_up: format!("ws-{}", self.next),
            name: String::new(),
            state: 0,
            coordinates: Vec::new(),
        });
    }

    fn workspace_mut(&mut self, key: &K) -> Option<&mut Entry<K>> {
        self.workspaces.iter_mut().find(|entry| entry.key == *key)
    }

    pub(crate) fn id(&mut self, key: &K, id: String) {
        if let Some(entry) = self.workspace_mut(key) {
            entry.id = Some(id);
        }
    }

    pub(crate) fn name(&mut self, key: &K, name: String) {
        if let Some(entry) = self.workspace_mut(key) {
            entry.name = name;
        }
    }

    pub(crate) fn state(&mut self, key: &K, state: u32) {
        if let Some(entry) = self.workspace_mut(key) {
            entry.state = state;
        }
    }

    /// The protocol's coordinates arrive as an array of native-endian words.
    pub(crate) fn coordinates(&mut self, key: &K, bytes: &[u8]) {
        if let Some(entry) = self.workspace_mut(key) {
            entry.coordinates = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|word| u32::from_ne_bytes(*word))
                .collect();
        }
    }

    pub(crate) fn workspace_removed(&mut self, key: &K) {
        self.workspaces.retain(|entry| entry.key != *key);
        for group in &mut self.groups {
            group.workspaces.retain(|member| member != key);
        }
    }

    pub(crate) fn group_added(&mut self, key: K) {
        self.groups.push(Group {
            key,
            outputs: Vec::new(),
            workspaces: Vec::new(),
        });
    }

    fn group_mut(&mut self, key: &K) -> Option<&mut Group<K>> {
        self.groups.iter_mut().find(|group| group.key == *key)
    }

    pub(crate) fn group_output_enter(&mut self, group: &K, output: u32) {
        if let Some(group) = self.group_mut(group)
            && !group.outputs.contains(&output)
        {
            group.outputs.push(output);
        }
    }

    pub(crate) fn group_output_leave(&mut self, group: &K, output: u32) {
        if let Some(group) = self.group_mut(group) {
            group.outputs.retain(|entered| *entered != output);
        }
    }

    pub(crate) fn group_workspace_enter(&mut self, group: &K, workspace: K) {
        if let Some(group) = self.group_mut(group)
            && !group.workspaces.contains(&workspace)
        {
            group.workspaces.push(workspace);
        }
    }

    pub(crate) fn group_workspace_leave(&mut self, group: &K, workspace: &K) {
        if let Some(group) = self.group_mut(group) {
            group.workspaces.retain(|member| member != workspace);
        }
    }

    pub(crate) fn group_removed(&mut self, key: &K) {
        self.groups.retain(|group| group.key != *key);
    }

    /// The key of the workspace `id` names.
    pub(crate) fn key_of(&self, id: &WorkspaceId) -> Option<K> {
        self.workspaces
            .iter()
            .find(|entry| identifier(entry) == id.0)
            .map(|entry| entry.key.clone())
    }

    pub(crate) fn snapshot(&self, outputs: &OutputNames) -> Vec<Workspace> {
        self.workspaces
            .iter()
            .map(|entry| Workspace {
                id: WorkspaceId(identifier(entry).to_owned()),
                name: entry.name.clone(),
                number: entry
                    .coordinates
                    .first()
                    .and_then(|coordinate| i32::try_from(*coordinate).ok()),
                output: self
                    .groups
                    .iter()
                    .find(|group| group.workspaces.contains(&entry.key))
                    .and_then(|group| group.outputs.iter().find_map(|output| outputs.get(output)))
                    .cloned(),
                active: entry.state & ACTIVE != 0,
                urgent: entry.state & URGENT != 0,
                hidden: entry.state & HIDDEN != 0,
            })
            .collect()
    }
}

/// The protocol's `id` is optional; a workspace without one is known by a made-up one that holds
/// while the workspaces are bound, and by the protocol's once that arrives.
fn identifier<K>(entry: &Entry<K>) -> &str {
    entry.id.as_deref().unwrap_or(&entry.made_up)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(book: &mut Book<u32>, key: u32, id: &str, name: &str, state: u32) {
        book.workspace_added(key);
        book.id(&key, id.into());
        book.name(&key, name.into());
        book.state(&key, state);
    }

    #[test]
    fn workspaces_with_the_same_name_and_no_id_have_ids_of_their_own() {
        let mut book = Book::default();
        for key in [1, 2] {
            book.workspace_added(key);
            book.name(&key, "main".into());
        }

        let ids: Vec<_> = book
            .snapshot(&OutputNames::new())
            .into_iter()
            .map(|workspace| workspace.id)
            .collect();

        assert_ne!(ids[0], ids[1]);
        assert_eq!(book.key_of(&ids[1]), Some(2));
    }

    #[test]
    fn a_workspace_has_the_output_of_its_group() {
        let mut book = Book::default();
        book.group_added(10);
        book.group_output_enter(&10, 7);
        workspace(&mut book, 1, "one", "1", ACTIVE);
        workspace(&mut book, 2, "two", "2", URGENT | HIDDEN);
        book.group_workspace_enter(&10, 1);
        let outputs = OutputNames::from([(7, "HEADLESS-1".to_owned())]);

        let workspaces = book.snapshot(&outputs);

        assert_eq!(workspaces.len(), 2);
        assert_eq!(workspaces[0].output.as_deref(), Some("HEADLESS-1"));
        assert!(workspaces[0].active && !workspaces[0].urgent && !workspaces[0].hidden);
        assert_eq!(workspaces[1].output, None);
        assert!(!workspaces[1].active && workspaces[1].urgent && workspaces[1].hidden);
    }

    #[test]
    fn a_workspace_that_moves_to_another_group_follows_its_output() {
        let mut book = Book::default();
        for (group, output) in [(10, 7), (11, 8)] {
            book.group_added(group);
            book.group_output_enter(&group, output);
        }
        workspace(&mut book, 1, "one", "1", 0);
        book.group_workspace_enter(&10, 1);
        book.group_workspace_leave(&10, &1);
        book.group_workspace_enter(&11, 1);
        let outputs = OutputNames::from([(7, "A".to_owned()), (8, "B".to_owned())]);

        assert_eq!(book.snapshot(&outputs)[0].output.as_deref(), Some("B"));
    }

    #[test]
    fn a_workspace_without_an_id_is_known_by_a_made_up_one_until_the_protocol_gives_it() {
        let mut book = Book::default();
        book.workspace_added(1);
        book.name(&1, "web".into());
        let made_up = book.snapshot(&OutputNames::new())[0].id.clone();
        assert_ne!(made_up, WorkspaceId("web".into()));
        assert_eq!(book.key_of(&made_up), Some(1));

        book.id(&1, "web-id".into());

        assert_eq!(
            book.snapshot(&OutputNames::new())[0].id,
            WorkspaceId("web-id".into())
        );
    }

    #[test]
    fn a_workspaces_number_is_its_first_coordinate() {
        let mut book = Book::default();
        workspace(&mut book, 1, "one", "1", 0);
        workspace(&mut book, 2, "two", "2", 0);
        let words: Vec<u8> = [3_u32, 9]
            .iter()
            .flat_map(|word| word.to_ne_bytes())
            .collect();
        book.coordinates(&1, &words);
        // a trailing partial word is dropped
        book.coordinates(&2, &[1, 0]);

        let numbers: Vec<_> = book
            .snapshot(&OutputNames::new())
            .into_iter()
            .map(|workspace| workspace.number)
            .collect();

        assert_eq!(numbers, [Some(3), None]);
    }

    #[test]
    fn a_removed_workspace_is_gone_from_the_list_and_its_group() {
        let mut book = Book::default();
        book.group_added(10);
        workspace(&mut book, 1, "one", "1", 0);
        book.group_workspace_enter(&10, 1);

        book.workspace_removed(&1);

        assert_eq!(book.snapshot(&OutputNames::new()).len(), 0);
        assert_eq!(book.key_of(&WorkspaceId("one".into())), None);
    }
}
