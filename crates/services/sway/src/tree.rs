//! Walks over sway's tree: the workspaces, the windows on each, and which of them are drawn.
//! Turning them into the published state is the state module's.

use std::collections::HashSet;

use crate::reply::{Node, NodeKind};
use crate::state::{GroupId, WindowId};

const SCRATCHPAD: &str = "__i3_scratch";

/// Where a node sits: among the floating windows, and inside which tab group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Scope {
    pub(crate) floating: bool,
    /// The outermost tabbed or stacked container around the node, if any.
    pub(crate) group: Option<i64>,
}

impl Scope {
    const FLOATING: Self = Self {
        floating: true,
        group: None,
    };

    /// The scope of `container`'s tiled children.
    fn inside(self, container: &Node) -> Self {
        Self {
            floating: self.floating,
            group: self
                .group
                .or_else(|| container.is_tabbed_or_stacked().then_some(container.id)),
        }
    }

    /// The group a window in this scope belongs to.
    pub(crate) fn group_of(self, window: &Node) -> GroupId {
        GroupId(self.group.unwrap_or(window.id))
    }
}

/// The workspaces in the tree with the name of their output, without the scratchpad.
pub(crate) fn workspaces(tree: &Node) -> impl Iterator<Item = (&str, &Node)> {
    tree.nodes
        .iter()
        .filter(|output| output.kind == NodeKind::Output)
        .flat_map(|output| {
            let name = output.name.as_deref().unwrap_or_default();
            output
                .nodes
                .iter()
                .filter(|workspace| {
                    workspace.kind == NodeKind::Workspace
                        && workspace.name.as_deref() != Some(SCRATCHPAD)
                })
                .map(move |workspace| (name, workspace))
        })
}

/// The windows hidden in the scratchpad with their scope, in tree order.
pub(crate) fn scratchpad(tree: &Node) -> Vec<(&Node, Scope)> {
    tree.nodes
        .iter()
        .flat_map(|output| &output.nodes)
        .filter(|workspace| workspace.name.as_deref() == Some(SCRATCHPAD))
        .flat_map(windows)
        .collect()
}

/// Every window on the workspace with its scope, the tiled ones first, in tree order.
pub(crate) fn windows(workspace: &Node) -> Vec<(&Node, Scope)> {
    fn walk<'a>(node: &'a Node, scope: Scope, found: &mut Vec<(&'a Node, Scope)>) {
        if node.is_window() {
            found.push((node, scope));
            return;
        }
        let inner = scope.inside(node);
        for child in &node.nodes {
            walk(child, inner, found);
        }
        for child in &node.floating_nodes {
            walk(child, Scope::FLOATING, found);
        }
    }
    let mut found = Vec::new();
    walk(workspace, Scope::default(), &mut found);
    found
}

/// The window that gets the focus when the workspace is shown: the first of each `focus` list,
/// followed down from the workspace. `None` for an empty workspace.
pub(crate) fn front(workspace: &Node) -> Option<WindowId> {
    let mut node = workspace;
    while !node.is_window() {
        let first = *node.focus.first()?;
        node = node
            .nodes
            .iter()
            .chain(&node.floating_nodes)
            .find(|child| child.id == first)?;
    }
    Some(WindowId(node.id))
}

/// The ids of the windows drawn on the workspace.
///
/// Of a tabbed or stacked container only the front tab is drawn. A fullscreen container or window
/// is drawn alone; otherwise the floating windows are drawn above the tiled ones.
pub(crate) fn drawn(workspace: &Node) -> HashSet<i64> {
    let mut ids = HashSet::new();
    match fullscreen(workspace) {
        Some(node) => collect(node, &mut ids),
        None => collect(workspace, &mut ids),
    }
    ids
}

/// The fullscreen node below `node`.
fn fullscreen(node: &Node) -> Option<&Node> {
    node.nodes
        .iter()
        .chain(&node.floating_nodes)
        .find_map(|child| {
            if child.fullscreen_mode > 0 {
                Some(child)
            } else {
                fullscreen(child)
            }
        })
}

/// Adds the ids of `node`'s drawn windows.
fn collect(node: &Node, ids: &mut HashSet<i64>) {
    if node.is_window() {
        ids.insert(node.id);
    } else if node.is_tabbed_or_stacked() {
        if let Some(front) = node.front() {
            collect(front, ids);
        }
        // floating windows are drawn above the tabs
        for child in &node.floating_nodes {
            collect(child, ids);
        }
    } else {
        for child in node.nodes.iter().chain(&node.floating_nodes) {
            collect(child, ids);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply;

    const TREE: &[u8] = include_bytes!("../tests/fixtures/tree.json");
    const TREE_SPLIT_TAB: &[u8] = include_bytes!("../tests/fixtures/tree-split-tab.json");

    fn tree(json: &[u8]) -> Node {
        reply::parse("get_tree", json).unwrap()
    }

    fn workspace<'a>(tree: &'a Node, name: &str) -> &'a Node {
        workspaces(tree)
            .find(|(_, workspace)| workspace.name.as_deref() == Some(name))
            .unwrap()
            .1
    }

    /// The drawn windows of `workspace`, sorted.
    fn drawn_in(workspace: &Node) -> Vec<i64> {
        let mut ids: Vec<i64> = drawn(workspace).into_iter().collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn floating_windows_of_a_tabbed_workspace_are_drawn() {
        let node = |id: i64, kind: &str| {
            serde_json::json!({
                "id": id, "type": kind, "layout": "none", "rect": {"x": 0, "y": 0, "width": 1, "height": 1},
                "app_id": "a", "pid": 1, "nodes": [], "floating_nodes": [], "focus": [], "focused": false
            })
        };
        let json = serde_json::json!({
            "id": 2, "type": "workspace", "name": "1", "layout": "tabbed",
            "rect": {"x": 0, "y": 0, "width": 1, "height": 1},
            "nodes": [node(3, "con"), node(4, "con")],
            "floating_nodes": [node(5, "floating_con")],
            "focus": [3, 4, 5], "focused": false
        });
        let workspace: Node = serde_json::from_value(json).unwrap();
        assert_eq!(drawn_in(&workspace), [3, 5]);
    }

    #[test]
    fn a_workspace_s_front_follows_the_focus_lists_down() {
        let tree = tree(TREE);
        let fronts: Vec<_> = ["1", "2", "3", "4", "5"]
            .map(|name| front(workspace(&tree, name)).map(|id| id.0))
            .into();
        assert_eq!(
            fronts,
            [Some(6), Some(11), Some(16), Some(21), Some(25)].to_vec()
        );
        let empty = br#"{"id": 1, "type": "workspace", "rect": {"x": 0, "y": 0, "width": 100, "height": 100}}"#;
        assert_eq!(front(&self::tree(empty)), None);
    }

    #[test]
    fn the_scratchpad_is_no_workspace() {
        let tree = tree(TREE);
        let found: Vec<(&str, &str)> = workspaces(&tree)
            .map(|(output, workspace)| (output, workspace.name.as_deref().unwrap()))
            .collect();
        assert_eq!(
            found,
            [
                ("HEADLESS-1", "1"),
                ("HEADLESS-1", "2"),
                ("HEADLESS-1", "3"),
                ("HEADLESS-1", "4"),
                ("HEADLESS-2", "5")
            ]
        );
    }

    #[test]
    fn tiled_and_floating_windows_are_all_drawn() {
        let tree = tree(TREE);
        assert_eq!(drawn_in(workspace(&tree, "1")), [5, 6, 7]);
    }

    #[test]
    fn a_tabbed_container_shows_its_front_tab_for_the_whole_group() {
        let tree = tree(TREE);
        // tab-b is in front of tab-a and of the split holding tab-c and tab-d
        assert_eq!(drawn_in(workspace(&tree, "2")), [11]);
        let groups: Vec<(i64, i64)> = windows(workspace(&tree, "2"))
            .into_iter()
            .map(|(window, scope)| (window.id, scope.group_of(window).0))
            .collect();
        assert_eq!(groups, [(9, 10), (11, 10), (12, 10), (14, 10)]);
    }

    #[test]
    fn a_split_in_front_of_a_tabbed_container_shows_all_its_windows() {
        let tree = tree(TREE_SPLIT_TAB);
        assert_eq!(drawn_in(workspace(&tree, "2")), [12, 14]);
    }

    #[test]
    fn a_stacked_container_shows_its_front_window() {
        let tree = tree(TREE);
        assert_eq!(drawn_in(workspace(&tree, "3")), [16]);
    }

    #[test]
    fn a_fullscreen_window_is_drawn_alone() {
        let tree = tree(TREE);
        assert_eq!(drawn_in(workspace(&tree, "4")), [21]);
        // the window behind it is in the group of its own
        let groups: Vec<(i64, i64)> = windows(workspace(&tree, "4"))
            .into_iter()
            .map(|(window, scope)| (window.id, scope.group_of(window).0))
            .collect();
        assert_eq!(groups, [(20, 20), (21, 21)]);
    }

    #[test]
    fn a_fullscreen_tab_keeps_its_tab_group() {
        let json = br#"{"id": 1, "type": "workspace", "rect": {"x": 0, "y": 0, "width": 100, "height": 100}, "nodes": [
            {"id": 2, "layout": "tabbed", "focus": [3, 4], "nodes": [
                {"id": 3, "pid": 1, "fullscreen_mode": 1, "rect": {"x": 0, "y": 0, "width": 200, "height": 100}},
                {"id": 4, "pid": 1}
            ]}
        ]}"#;
        let workspace = tree(json);
        assert_eq!(drawn_in(&workspace), [3]);
    }

    #[test]
    fn floating_windows_inside_a_floating_container_are_floating() {
        let json = br#"{"id": 1, "type": "workspace", "rect": {"x": 0, "y": 0, "width": 100, "height": 100},
            "floating_nodes": [
                {"id": 2, "layout": "splith", "rect": {"x": 10, "y": 10, "width": 40, "height": 20}, "nodes": [
                    {"id": 3, "pid": 1, "rect": {"x": 10, "y": 10, "width": 20, "height": 20}},
                    {"id": 4, "pid": 1, "rect": {"x": 30, "y": 10, "width": 20, "height": 20}}
                ]}
            ]}"#;
        let workspace = tree(json);
        assert_eq!(drawn_in(&workspace), [3, 4]);
        assert!(windows(&workspace).iter().all(|(_, scope)| scope.floating));
    }
}
