//! The windows' most-recently-used order, the one piece of state the service keeps across events:
//! sway doesn't report it.
//!
//! # Notes
//!
//! - **Most-recently-used order:** seed from the tree's per-container `focus` lists (depth-first),
//!   then follow `window::focus` (to the front) and `window::close`. It's the only state kept
//!   across events; windows never focused since come last.

use crate::reply::{Node, NodeKind};
use crate::state::WindowId;
use crate::tree;

/// Whether the focus in `tree` is on nothing or on a workspace rather than on a window or
/// container: what a layer surface holding the keyboard leaves behind when the window that had the
/// focus closes (nothing while the layer holds it, the workspace once it lets go).
pub(crate) fn focus_is_lost(tree: &Node) -> bool {
    fn focused(node: &Node) -> Option<&Node> {
        if node.focused {
            return Some(node);
        }
        node.nodes
            .iter()
            .chain(&node.floating_nodes)
            .find_map(focused)
    }
    focused(tree).is_none_or(|node| node.kind == NodeKind::Workspace)
}

/// Window ids, most recently focused first.
#[derive(Debug, Default)]
pub(crate) struct History(Vec<WindowId>);

impl History {
    /// The best guess before any event: every container's children in its focus order, depth
    /// first. Children missing from a focus list come after the listed ones, in tree order.
    pub(crate) fn seed(tree: &Node) -> Self {
        fn walk(node: &Node, order: &mut Vec<WindowId>) {
            if node.is_window() {
                order.push(WindowId(node.id));
                return;
            }
            let mut children: Vec<&Node> = node.nodes.iter().chain(&node.floating_nodes).collect();
            children.sort_by_key(|child| {
                node.focus
                    .iter()
                    .position(|id| *id == child.id)
                    .unwrap_or(usize::MAX)
            });
            for child in children {
                walk(child, order);
            }
        }
        let mut order = Vec::new();
        walk(tree, &mut order);
        Self(order)
    }

    /// Adds the windows of `tree` the history doesn't know after the ones it does: events keep
    /// the order of the windows focused since, the tree's focus lists the rest.
    pub(crate) fn fill(&mut self, tree: &Node) {
        let seed = Self::seed(tree);
        let known = self.0.clone();
        self.0
            .extend(seed.0.into_iter().filter(|window| !known.contains(window)));
    }

    /// Moves the window to the front, after sway's `window::focus` event.
    pub(crate) fn focus(&mut self, window: WindowId) {
        self.0.retain(|known| *known != window);
        self.0.insert(0, window);
    }

    /// Forgets the window, after sway's `window::close` event.
    pub(crate) fn close(&mut self, window: WindowId) {
        self.0.retain(|known| *known != window);
    }

    /// The window that should take the focus when `closed` closes, with the name of their
    /// workspace, if `closed` is the most recent window of its workspace in `tree` (read before the
    /// close): the next most recent one. Whether to focus it is for `focus_is_lost` and the
    /// workspace's being the focused one to say after the close: a destroyed container hands the
    /// focus to its sibling only when it had the seat's focus (`handle_seat_node_destroy`), so
    /// while a layer surface holds the keyboard sway forgets the window and focuses the workspace
    /// once the layer lets go.
    pub(crate) fn successor_after_close(
        &self,
        tree: &Node,
        closed: WindowId,
    ) -> Option<(WindowId, String)> {
        let (_, workspace) = tree::workspaces(tree).find(|(_, workspace)| {
            tree::windows(workspace)
                .iter()
                .any(|(window, _)| window.id == closed.0)
        })?;
        let mut others: Vec<WindowId> = tree::windows(workspace)
            .iter()
            .map(|(window, _)| WindowId(window.id))
            .collect();
        others.sort_by_key(|window| self.rank(*window).unwrap_or(usize::MAX));
        let successor = (others.first() == Some(&closed))
            .then(|| others.get(1).copied())
            .flatten()?;
        Some((successor, workspace.name.clone().unwrap_or_default()))
    }

    /// The most recently focused window on the workspace named `workspace` in `tree`.
    pub(crate) fn latest_on(&self, tree: &Node, workspace: &str) -> Option<WindowId> {
        let (_, workspace) = tree::workspaces(tree)
            .find(|(_, candidate)| candidate.name.as_deref() == Some(workspace))?;
        tree::windows(workspace)
            .iter()
            .map(|(window, _)| WindowId(window.id))
            .min_by_key(|window| self.rank(*window).unwrap_or(usize::MAX))
    }

    /// The window's place, 0 for the most recent; `None` for a window never focused since the
    /// seed.
    pub(crate) fn rank(&self, window: WindowId) -> Option<usize> {
        self.0.iter().position(|known| *known == window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply;

    const TREE: &[u8] = include_bytes!("../tests/fixtures/tree.json");

    fn ids(history: &History) -> Vec<i64> {
        history.0.iter().map(|id| id.0).collect()
    }

    #[test]
    fn the_seed_follows_every_focus_list_depth_first() {
        let tree: Node = reply::parse("get_tree", TREE).unwrap();
        // HEADLESS-1 before HEADLESS-2 by the root's focus; on HEADLESS-1, workspaces 1, 3, 4, 2;
        // within them right, left, float; stack-a, stack-b; full, behind; then the tabbed
        // container's tab-b, the split's tab-d and tab-c, and tab-a. The scratchpad's output isn't
        // in the root's focus list, so its window comes last.
        assert_eq!(
            ids(&History::seed(&tree)),
            [6, 5, 7, 16, 18, 21, 20, 11, 14, 12, 9, 25, 22]
        );
    }

    #[test]
    fn fill_keeps_what_events_ordered_and_adds_the_rest_in_seed_order() {
        let tree: Node = reply::parse("get_tree", TREE).unwrap();
        let mut history = History(vec![WindowId(7), WindowId(99)]);
        history.fill(&tree);
        assert_eq!(
            ids(&history),
            [7, 99, 6, 5, 16, 18, 21, 20, 11, 14, 12, 9, 25, 22]
        );
    }

    #[test]
    fn the_latest_window_of_a_workspace_is_the_most_recently_focused_there() {
        let tree: Node = reply::parse("get_tree", TREE).unwrap();
        let mut history = History::seed(&tree);
        assert_eq!(history.latest_on(&tree, "1"), Some(WindowId(6)));
        history.focus(WindowId(7));
        assert_eq!(history.latest_on(&tree, "1"), Some(WindowId(7)));
        assert_eq!(history.latest_on(&tree, "nowhere"), None);
    }

    #[test]
    fn focus_moves_a_window_to_the_front() {
        let mut history = History(vec![WindowId(1), WindowId(2), WindowId(3)]);
        history.focus(WindowId(3));
        assert_eq!(ids(&history), [3, 1, 2]);
        history.focus(WindowId(3));
        assert_eq!(ids(&history), [3, 1, 2]);
        history.focus(WindowId(4));
        assert_eq!(ids(&history), [4, 3, 1, 2]);
    }

    fn unfocused(tree: &mut Node) {
        tree.focused = false;
        for child in tree.nodes.iter_mut().chain(&mut tree.floating_nodes) {
            unfocused(child);
        }
    }

    fn focus(tree: &mut Node, id: Option<i64>) {
        tree.focused = Some(tree.id) == id;
        for child in tree.nodes.iter_mut().chain(&mut tree.floating_nodes) {
            focus(child, id);
        }
    }

    /// The windows of the first workspace with several, most recent first.
    fn crowded(tree: &Node, history: &History) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = tree::workspaces(tree)
            .map(|(_, workspace)| tree::windows(workspace))
            .find(|windows| windows.len() > 1)
            .map(|windows| {
                windows
                    .iter()
                    .map(|(window, _)| WindowId(window.id))
                    .collect()
            })
            .unwrap_or_default();
        windows.sort_by_key(|window| history.rank(*window).unwrap_or(usize::MAX));
        windows
    }

    #[test]
    fn the_next_window_of_the_workspace_takes_over_from_the_most_recent_one_that_closes() {
        let mut tree: Node = reply::parse("get_tree", TREE).unwrap();
        let history = History::seed(&tree);
        let windows = crowded(&tree, &history);
        assert!(
            windows.len() > 1,
            "the fixture has a workspace with windows"
        );

        assert!(!focus_is_lost(&tree), "the fixture has a focused window");
        unfocused(&mut tree);
        assert!(focus_is_lost(&tree), "a layer surface holds the keyboard");
        let workspace_id = tree::workspaces(&tree).next().map(|(_, ws)| ws.id);
        focus(&mut tree, workspace_id);
        assert!(focus_is_lost(&tree), "the workspace has the focus");
        assert_eq!(
            history
                .successor_after_close(&tree, windows[0])
                .map(|(window, _)| window),
            Some(windows[1])
        );
        assert_eq!(
            history.successor_after_close(&tree, windows[1]),
            None,
            "a window that wasn't the most recent leaves the focus alone"
        );
        assert_eq!(history.successor_after_close(&tree, WindowId(-1)), None);
    }

    #[test]
    fn a_last_window_has_no_successor() {
        let tree: Node = reply::parse("get_tree", TREE).unwrap();
        let history = History::seed(&tree);
        let alone = tree::workspaces(&tree)
            .map(|(_, workspace)| tree::windows(workspace))
            .find(|windows| windows.len() == 1)
            .map(|windows| WindowId(windows[0].0.id));
        if let Some(alone) = alone {
            assert_eq!(history.successor_after_close(&tree, alone), None);
        }
    }

    #[test]
    fn close_forgets_a_window() {
        let mut history = History(vec![WindowId(1), WindowId(2), WindowId(3)]);
        history.close(WindowId(2));
        assert_eq!(ids(&history), [1, 3]);
        history.close(WindowId(9));
        assert_eq!(ids(&history), [1, 3]);
        assert_eq!(history.rank(WindowId(3)), Some(1));
        assert_eq!(history.rank(WindowId(2)), None);
    }

    #[test]
    fn every_workspace_hands_over_within_itself() {
        let tree: Node = reply::parse("get_tree", TREE).unwrap();
        let history = History::seed(&tree);
        let mut crowded = 0;
        for (_, workspace) in tree::workspaces(&tree) {
            let mut windows: Vec<WindowId> = tree::windows(workspace)
                .iter()
                .map(|(window, _)| WindowId(window.id))
                .collect();
            if windows.len() < 2 {
                continue;
            }
            crowded += 1;
            windows.sort_by_key(|window| history.rank(*window).unwrap_or(usize::MAX));
            assert_eq!(
                history.successor_after_close(&tree, windows[0]),
                Some((windows[1], workspace.name.clone().unwrap_or_default()))
            );
        }
        assert!(
            crowded > 1,
            "the fixture has several workspaces with windows"
        );
    }
}
