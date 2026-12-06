//! The windows and workspaces of sway's replies and the focus history, which the `Compositor`
//! projection and the `Sway` view are made from. Plain data: no type of sway's replies appears
//! here.

use std::collections::{HashMap, HashSet};

use atria_core::definition::Shape;
use atria_core::{MAX_NAME_CHARS, bounded_line};
use serde::Deserialize;

use crate::history::History;
use crate::reply::{Node, NodeKind, WorkspaceReply};
use crate::tree::{self, Scope};

/// The windows and workspaces, as one snapshot of the latest replies.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Snapshot {
    /// The workspaces in sway's order, without the scratchpad.
    pub(crate) workspaces: Vec<Workspace>,
    /// The windows outside the scratchpad, most recently focused first. Windows not focused since
    /// the service connected come in the order of the containers' focus lists; new windows that
    /// never had focus come last.
    pub(crate) windows: Vec<Window>,
    /// The windows that belong to the scratchpad, the hidden ones first, then those shown on a
    /// workspace, each in tree order. The shown ones are in [`Snapshot::windows`] too.
    pub(crate) scratchpad: Vec<Window>,
}

/// A sway workspace.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Workspace {
    /// Its name, such as `1` or `2: web`.
    pub(crate) name: String,
    /// The number its name starts with, `None` when it doesn't start with one.
    pub(crate) number: Option<i32>,
    /// The name of its output.
    pub(crate) output: String,
    /// Whether it's the workspace with the seat's focus.
    pub(crate) focused: bool,
    /// Whether its output shows it.
    pub(crate) visible: bool,
    /// Whether one of its windows is urgent.
    pub(crate) urgent: bool,
    /// Its area in logical pixels, without the space bars take.
    pub(crate) rect: Rect,
    /// The area's top left relative to its output's.
    pub(crate) x: i32,
    pub(crate) y: i32,
    /// Its windows in tree order, the tiled ones first.
    pub(crate) windows: Vec<WindowId>,
    /// The window that gets the focus when the workspace is shown, found by following the focus
    /// order down from the workspace; `None` when it has no window.
    pub(crate) front: Option<WindowId>,
}

/// A window: a sway container that holds a Wayland or X11 client.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags, as sway reports them and the library's struct mirrors them"
)]
pub(crate) struct Window {
    /// sway's container id, which [`Command::Focus`](crate::Command::Focus) takes.
    pub(crate) id: WindowId,
    /// Its `ext-foreign-toplevel-list` identifier, which `CaptureWindow.id` has too; `None` before sway
    /// 1.11, which doesn't report it, and for a window it hasn't announced yet.
    pub(crate) identifier: Option<String>,
    /// The Wayland app id, or the X11 class when there's no app id; empty when there's neither.
    pub(crate) app_id: String,
    /// Its title, empty when it has none.
    pub(crate) title: String,
    /// The name of its workspace.
    pub(crate) workspace: String,
    /// The name of its workspace's output.
    pub(crate) output: String,
    /// Whether it has the seat's focus.
    pub(crate) focused: bool,
    /// Whether it asks for attention.
    pub(crate) urgent: bool,
    /// Whether it floats.
    pub(crate) floating: bool,
    /// Whether it's fullscreen itself.
    pub(crate) fullscreen: bool,
    /// The outermost tabbed or stacked container around it, or its own id: the windows of one tab
    /// group share it.
    pub(crate) group: GroupId,
    /// Its left edge in logical pixels, relative to its workspace's origin. Floating and
    /// fullscreen windows can reach beyond the workspace. All four are 0 for a window hidden in
    /// the scratchpad.
    pub(crate) x: i32,
    /// Its top edge, as `x`.
    pub(crate) y: i32,
    /// Its width in logical pixels.
    pub(crate) width: i32,
    /// Its height in logical pixels.
    pub(crate) height: i32,
    /// Whether it is drawn on its workspace: not behind the front tab of a tabbed or stacked
    /// container, not hidden by a fullscreen window, and not in the scratchpad.
    pub(crate) visible: bool,
    /// Its place in the stacking order of its workspace, 0 at the bottom: the tiled windows in
    /// tree order, then the floating ones as sway stacks them. 0 for a hidden scratchpad window.
    pub(crate) z: i32,
    /// Whether its process is the shell's, see [`atria_compositor::is_shell_process`].
    pub(crate) own: bool,
    /// Whether it belongs to the scratchpad, and whether it's hidden there.
    pub(crate) scratchpad: Scratchpad,
}

/// A window's relation to the scratchpad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "SwayScratchpad")]
pub enum Scratchpad {
    /// It doesn't belong to the scratchpad.
    None,
    /// It's hidden in the scratchpad: it has no workspace or output.
    Hidden,
    /// It belongs to the scratchpad and `scratchpad show` brought it out onto a workspace.
    Shown,
}

/// A rectangle in logical pixels, as sway's replies carry it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct Rect {
    /// Left edge.
    pub(crate) x: i32,
    /// Top edge.
    pub(crate) y: i32,
    /// Width.
    pub(crate) width: i32,
    /// Height.
    pub(crate) height: i32,
}

/// A window's sway container id. Stable while the window exists; sway doesn't reuse it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct WindowId(pub(crate) i64);

/// Identifies the windows of one tab group: the id of the outermost tabbed or stacked container
/// around them, otherwise the window's own id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GroupId(pub(crate) i64);

/// Puts the snapshot together from the latest replies and the focus history.
pub(crate) fn snapshot(tree: &Node, workspaces: &[WorkspaceReply], history: &History) -> Snapshot {
    let in_tree: HashMap<i64, &Node> = tree::workspaces(tree)
        .map(|(_, workspace)| (workspace.id, workspace))
        .collect();
    let shown: HashSet<i64> = workspaces
        .iter()
        .filter(|workspace| workspace.visible)
        .map(|workspace| workspace.id)
        .collect();
    let mut windows: Vec<Window> = tree::workspaces(tree)
        .flat_map(|(output, workspace)| {
            let is_shown = shown.contains(&workspace.id);
            let name = workspace.name.as_deref().unwrap_or_default();
            let drawn = tree::drawn(workspace);
            tree::windows(workspace)
                .into_iter()
                .enumerate()
                .map(move |(z, (node, scope))| {
                    let place = Place {
                        workspace: name,
                        output,
                        origin: workspace.rect,
                        visible: is_shown && drawn.contains(&node.id),
                        z: i32::try_from(z).unwrap_or(i32::MAX),
                    };
                    window(node, scope, &place)
                })
        })
        .collect();
    let scratchpad = tree::scratchpad(tree)
        .into_iter()
        .map(|(node, scope)| Window {
            scratchpad: Scratchpad::Hidden,
            ..window(node, scope, &Place::HIDDEN)
        })
        .chain(
            windows
                .iter()
                .filter(|window| window.scratchpad == Scratchpad::Shown)
                .cloned(),
        )
        .collect();
    windows.sort_by_key(|window| history.rank(window.id).unwrap_or(usize::MAX));

    let outputs: HashMap<&str, Rect> = tree
        .nodes
        .iter()
        .filter(|output| output.kind == NodeKind::Output)
        .filter_map(|output| Some((output.name.as_deref()?, output.rect)))
        .collect();
    Snapshot {
        workspaces: workspaces
            .iter()
            .map(|workspace| {
                let rect = in_tree
                    .get(&workspace.id)
                    .map_or(workspace.rect, |node| node.rect);
                let output = outputs
                    .get(workspace.output.as_str())
                    .copied()
                    .unwrap_or_default();
                Workspace {
                    name: workspace.name.clone(),
                    number: (workspace.num >= 0).then_some(workspace.num),
                    output: workspace.output.clone(),
                    focused: workspace.focused,
                    visible: workspace.visible,
                    urgent: workspace.urgent,
                    // the tree's rectangle, which the windows' origins are made from
                    rect,
                    x: rect.x.saturating_sub(output.x),
                    y: rect.y.saturating_sub(output.y),
                    windows: in_tree
                        .get(&workspace.id)
                        .map(|node| {
                            tree::windows(node)
                                .into_iter()
                                .map(|(window, _)| WindowId(window.id))
                                .collect()
                        })
                        .unwrap_or_default(),
                    front: in_tree
                        .get(&workspace.id)
                        .and_then(|node| tree::front(node)),
                }
            })
            .collect(),
        windows,
        scratchpad,
    }
}

/// Where a window sits when the state is put together.
struct Place<'a> {
    workspace: &'a str,
    output: &'a str,
    /// The workspace's rectangle, which the window's is made relative to.
    origin: Rect,
    visible: bool,
    z: i32,
}

impl Place<'_> {
    /// A window hidden in the scratchpad, which has no workspace.
    const HIDDEN: Self = Place {
        workspace: "",
        output: "",
        origin: Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        },
        visible: false,
        z: 0,
    };
}

fn window(node: &Node, scope: Scope, place: &Place<'_>) -> Window {
    let hidden = place.workspace.is_empty();
    let relative = |edge: i32, origin: i32| {
        if hidden {
            0
        } else {
            edge.saturating_sub(origin)
        }
    };
    Window {
        id: WindowId(node.id),
        identifier: node
            .foreign_toplevel_identifier
            .clone()
            .filter(|identifier| !identifier.is_empty()),
        app_id: bounded_line(
            node.app_id
                .clone()
                .or_else(|| node.window_properties.as_ref()?.class.clone())
                .unwrap_or_default(),
            MAX_NAME_CHARS,
        ),
        title: bounded_line(node.name.clone().unwrap_or_default(), MAX_NAME_CHARS),
        workspace: place.workspace.to_owned(),
        output: place.output.to_owned(),
        focused: node.focused,
        urgent: node.urgent,
        floating: scope.floating,
        fullscreen: node.fullscreen_mode > 0,
        group: scope.group_of(node),
        x: relative(node.rect.x, place.origin.x),
        y: relative(node.rect.y, place.origin.y),
        width: if hidden { 0 } else { node.rect.width },
        height: if hidden { 0 } else { node.rect.height },
        visible: place.visible,
        z: place.z,
        own: atria_compositor::is_shell_process(node.pid),
        scratchpad: match node.scratchpad_state.as_deref() {
            None | Some("none") => Scratchpad::None,
            Some(_) => Scratchpad::Shown,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reply;

    const TREE: &[u8] = include_bytes!("../tests/fixtures/tree.json");
    const WORKSPACES: &[u8] = include_bytes!("../tests/fixtures/workspaces.json");

    fn recorded(history: impl FnOnce(&Node) -> History) -> Snapshot {
        let tree: Node = reply::parse("get_tree", TREE).unwrap();
        let workspaces: Vec<WorkspaceReply> = reply::parse("get_workspaces", WORKSPACES).unwrap();
        snapshot(&tree, &workspaces, &history(&tree))
    }

    fn set(node: &mut Node, id: i64, rect: Rect) {
        if node.id == id {
            node.rect = rect;
        }
        for child in node.nodes.iter_mut().chain(&mut node.floating_nodes) {
            set(child, id, rect);
        }
    }

    #[test]
    fn a_workspaces_rectangle_comes_from_the_tree_its_windows_are_made_from() {
        let mut tree: Node = reply::parse("get_tree", TREE).unwrap();
        let workspaces: Vec<WorkspaceReply> = reply::parse("get_workspaces", WORKSPACES).unwrap();
        let tree_rect = Rect {
            x: 0,
            y: 30,
            width: 1920,
            height: 1050,
        };
        let id = workspaces[0].id;
        let node = tree::workspaces(&tree)
            .map(|(_, workspace)| workspace.id)
            .find(|found| *found == id);
        assert!(node.is_some());
        set(&mut tree, id, tree_rect);
        let state = snapshot(&tree, &workspaces, &History::seed(&tree));
        assert_eq!(state.workspaces[0].rect, tree_rect);
    }

    #[test]
    fn a_workspaces_origin_and_a_windows_place_add_up_to_its_place_on_its_output() {
        let mut tree: Node = reply::parse("get_tree", TREE).unwrap();
        let workspaces: Vec<WorkspaceReply> = reply::parse("get_workspaces", WORKSPACES).unwrap();
        // HEADLESS-2 starts at x 1920: a bar of 30 px and gaps of 14 px
        let area = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        set(&mut tree, 24, area(1934, 30, 1892, 1036));
        set(&mut tree, 25, area(1941, 44, 800, 600));
        let state = snapshot(&tree, &workspaces, &History::seed(&tree));
        let workspace = state.workspaces.iter().find(|ws| ws.name == "5").unwrap();
        let window = state.windows.iter().find(|w| w.id == WindowId(25)).unwrap();
        assert_eq!((workspace.x, workspace.y), (14, 30));
        assert_eq!((workspace.x + window.x, workspace.y + window.y), (21, 44));
    }

    fn app_ids(state: &Snapshot) -> Vec<&str> {
        state
            .windows
            .iter()
            .map(|window| window.app_id.as_str())
            .collect()
    }

    #[test]
    fn workspaces_carry_their_flags() {
        type Flags<'a> = (&'a str, Option<i32>, &'a str, bool, bool);
        let state = recorded(History::seed);
        let flags: Vec<Flags<'_>> = state
            .workspaces
            .iter()
            .map(|workspace| {
                (
                    workspace.name.as_str(),
                    workspace.number,
                    workspace.output.as_str(),
                    workspace.focused,
                    workspace.visible,
                )
            })
            .collect();
        assert_eq!(
            flags,
            [
                ("1", Some(1), "HEADLESS-1", true, true),
                ("2", Some(2), "HEADLESS-1", false, false),
                ("3", Some(3), "HEADLESS-1", false, false),
                ("4", Some(4), "HEADLESS-1", false, false),
                ("5", Some(5), "HEADLESS-2", false, true),
            ]
        );
        let fronts: Vec<_> = state
            .workspaces
            .iter()
            .map(|workspace| workspace.front)
            .collect();
        assert_eq!(fronts, [6, 11, 16, 21, 25].map(|id| Some(WindowId(id))));
    }

    #[test]
    fn a_window_of_a_hidden_workspace_isnt_visible() {
        let state = recorded(History::seed);
        let shown: Vec<&str> = state
            .workspaces
            .iter()
            .filter(|workspace| workspace.visible)
            .map(|workspace| workspace.name.as_str())
            .collect();
        assert_eq!(shown, ["1", "5"]);
        let hidden: Vec<_> = state
            .windows
            .iter()
            .filter(|window| !shown.contains(&window.workspace.as_str()))
            .collect();
        assert!(hidden.len() > 1);
        assert!(hidden.iter().all(|window| !window.visible));
        let visible = |app_id: &str| {
            state
                .windows
                .iter()
                .find(|window| window.app_id == app_id)
                .unwrap()
                .visible
        };
        assert!(visible("right") && visible("other"));
    }

    #[test]
    fn windows_come_in_the_seeded_order_without_the_scratchpad() {
        let state = recorded(History::seed);
        assert_eq!(
            app_ids(&state),
            [
                "right", "left", "float", "stack-a", "stack-b", "full", "behind", "tab-b", "tab-d",
                "tab-c", "tab-a", "other"
            ]
        );
        let right = &state.windows[0];
        assert_eq!(
            *right,
            Window {
                id: WindowId(6),
                identifier: Some("d64c5d4e77d291d5588279320e5a5915".into()),
                app_id: "right".into(),
                title: "right".into(),
                workspace: "1".into(),
                output: "HEADLESS-1".into(),
                focused: true,
                urgent: false,
                floating: false,
                fullscreen: false,
                group: GroupId(6),
                x: 960,
                y: 25,
                width: 960,
                height: 1055,
                visible: true,
                z: 1,
                own: false,
                scratchpad: Scratchpad::None,
            }
        );
        let flags = |app_id: &str| {
            let window = state
                .windows
                .iter()
                .find(|window| window.app_id == app_id)
                .unwrap();
            (window.floating, window.fullscreen, window.group.0)
        };
        assert_eq!(flags("float"), (true, false, 7));
        assert_eq!(flags("full"), (false, true, 21));
        assert_eq!(flags("tab-c"), (false, false, 10));
        assert_eq!(
            state
                .windows
                .iter()
                .find(|window| window.app_id == "other")
                .unwrap()
                .output,
            "HEADLESS-2"
        );
    }

    #[test]
    fn focused_windows_come_first_and_unknown_ones_last() {
        let state = recorded(|tree| {
            let mut history = History::seed(tree);
            history.focus(WindowId(25));
            history.focus(WindowId(9));
            history.close(WindowId(6));
            history
        });
        assert_eq!(
            app_ids(&state),
            [
                "tab-a", "other", "left", "float", "stack-a", "stack-b", "full", "behind", "tab-b",
                "tab-d", "tab-c", "right"
            ]
        );
    }

    #[test]
    fn an_x11_window_without_app_id_is_known_by_its_class() {
        let tree: Node = reply::parse(
            "get_tree",
            br#"{"id": 1, "type": "root", "nodes": [{"id": 2, "type": "output", "name": "X-1", "nodes": [
                {"id": 3, "type": "workspace", "name": "1", "nodes": [
                    {"id": 4, "pid": 7, "app_id": null, "name": "xterm", "window_properties": {"class": "XTerm"}},
                    {"id": 5, "pid": 8, "app_id": null, "name": null}
                ]}
            ]}]}"#,
        )
        .unwrap();
        let state = snapshot(&tree, &[], &History::default());
        let names: Vec<(&str, &str)> = state
            .windows
            .iter()
            .map(|window| (window.app_id.as_str(), window.title.as_str()))
            .collect();
        assert_eq!(names, [("XTerm", "xterm"), ("", "")]);
    }

    #[test]
    fn a_window_of_the_shells_process_is_own() {
        let tree = |pid: i64| -> Node {
            reply::parse(
                "get_tree",
                format!(
                    r#"{{"id": 1, "type": "root", "nodes": [{{"id": 2, "type": "output", "name": "X-1", "nodes": [
                        {{"id": 3, "type": "workspace", "name": "1", "nodes": [
                            {{"id": 4, "pid": {pid}, "app_id": "dialog", "name": "d"}},
                            {{"id": 5, "pid": 1, "app_id": "other", "name": "n"}}
                        ]}}
                    ]}}]}}"#
                )
                .as_bytes(),
            )
            .unwrap()
        };
        let own = |pid: i64| -> Vec<(String, bool)> {
            snapshot(&tree(pid), &[], &History::default())
                .windows
                .iter()
                .map(|window| (window.app_id.clone(), window.own))
                .collect()
        };
        let shell = i64::from(std::process::id());
        assert_eq!(
            own(shell),
            [("dialog".into(), true), ("other".into(), false)]
        );
        assert_eq!(
            own(shell + 1),
            [("dialog".into(), false), ("other".into(), false)]
        );
    }

    #[test]
    fn a_workspace_without_a_number_has_none() {
        let workspaces: Vec<WorkspaceReply> = reply::parse(
            "get_workspaces",
            br#"[{"id": 3, "name": "web", "num": -1, "output": "X-1"}]"#,
        )
        .unwrap();
        let state = snapshot(&Node::default(), &workspaces, &History::default());
        assert_eq!(state.workspaces[0].number, None);
    }

    /// (app id, x, y, width, height, visible, z) of the windows on workspace `name`, by z.
    fn boxes(state: &Snapshot, name: &str) -> Vec<(String, [i32; 4], bool, i32)> {
        let mut windows: Vec<_> = state
            .windows
            .iter()
            .filter(|window| window.workspace == name)
            .collect();
        windows.sort_by_key(|window| window.z);
        windows
            .into_iter()
            .map(|window| {
                (
                    window.app_id.clone(),
                    [window.x, window.y, window.width, window.height],
                    window.visible,
                    window.z,
                )
            })
            .collect()
    }

    #[test]
    fn windows_have_their_boxes_in_the_workspace_and_floating_ones_above() {
        let state = recorded(History::seed);
        // left and right side by side below their title bars; the floating window hangs off the
        // top left corner at -200,-75
        let expected = |app: &str, rect: [i32; 4], z| (app.to_owned(), rect, true, z);
        assert_eq!(
            boxes(&state, "1"),
            [
                expected("left", [0, 25, 960, 1055], 0),
                expected("right", [960, 25, 960, 1055], 1),
                expected("float", [-200, -75, 598, 366], 2),
            ]
        );
    }

    #[test]
    fn only_the_front_tab_is_visible_and_a_fullscreen_window_hides_the_rest() {
        let tree: Node = reply::parse("get_tree", TREE).unwrap();
        let mut workspaces: Vec<WorkspaceReply> =
            reply::parse("get_workspaces", WORKSPACES).unwrap();
        for workspace in &mut workspaces {
            workspace.visible = true;
        }
        let state = snapshot(&tree, &workspaces, &History::seed(&tree));
        let visible = |name: &str| -> Vec<String> {
            boxes(&state, name)
                .into_iter()
                .filter(|(_, _, visible, _)| *visible)
                .map(|(app, ..)| app)
                .collect()
        };
        assert_eq!(visible("2"), ["tab-b"]);
        assert_eq!(visible("3"), ["stack-a"]);
        assert_eq!(visible("4"), ["full"]);
        assert_eq!(boxes(&state, "4").len(), 2);
    }

    #[test]
    fn workspaces_list_their_windows_in_tree_order() {
        let state = recorded(History::seed);
        let windows = |name: &str| -> Vec<&str> {
            let workspace = state.workspaces.iter().find(|w| w.name == name).unwrap();
            workspace
                .windows
                .iter()
                .map(|id| {
                    let window = state.windows.iter().find(|w| w.id == *id).unwrap();
                    window.app_id.as_str()
                })
                .collect()
        };
        assert_eq!(windows("1"), ["left", "right", "float"]);
        assert_eq!(windows("5"), ["other"]);
    }

    #[test]
    fn the_scratchpad_holds_hidden_windows_and_shown_ones() {
        let state = recorded(History::seed);
        let hidden = Window {
            id: WindowId(22),
            identifier: Some("8f2ca26616a83bdf2f74c228e085b26c".into()),
            app_id: "hidden".into(),
            title: "hidden".into(),
            workspace: String::new(),
            output: String::new(),
            focused: false,
            urgent: false,
            floating: true,
            fullscreen: false,
            group: GroupId(22),
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            visible: false,
            z: 0,
            own: false,
            scratchpad: Scratchpad::Hidden,
        };
        assert_eq!(state.scratchpad, [hidden]);

        let mut tree: serde_json::Value = serde_json::from_slice(TREE).unwrap();
        tree["nodes"][1]["nodes"][0]["floating_nodes"][0]["scratchpad_state"] = "changed".into();
        let tree: Node = serde_json::from_value(tree).unwrap();
        let state = snapshot(&tree, &[], &History::default());
        let scratchpad: Vec<(i64, Scratchpad)> = state
            .scratchpad
            .iter()
            .map(|window| (window.id.0, window.scratchpad))
            .collect();
        assert_eq!(
            scratchpad,
            [(22, Scratchpad::Hidden), (7, Scratchpad::Shown)]
        );
        let shown = state.windows.iter().find(|w| w.id == WindowId(7)).unwrap();
        assert_eq!(shown.scratchpad, Scratchpad::Shown);
    }

    /// Five workspaces of six windows each, as sway's tree: four tiled and two floating.
    fn thirty_windows() -> Node {
        let window = |id: i64, x: i64, floating: bool| {
            serde_json::json!({
                "id": id, "pid": 1, "app_id": format!("app-{id}"), "name": format!("window {id}"),
                "focused": false, "scratchpad_state": "none",
                "rect": {"x": x, "y": 23, "width": if floating { 600 } else { 480 }, "height": if floating { 400 } else { 1057 }},
            })
        };
        let workspace = |n: i64| {
            let base = n * 100;
            serde_json::json!({
                "id": base, "type": "workspace", "name": n.to_string(),
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                "nodes": (0..4).map(|i| window(base + 1 + i, i * 480, false)).collect::<Vec<_>>(),
                "floating_nodes": (0..2).map(|i| window(base + 5 + i, 100 + i * 200, true)).collect::<Vec<_>>(),
            })
        };
        serde_json::from_value(serde_json::json!({
            "id": 1, "type": "root", "nodes": [{
                "id": 2, "type": "output", "name": "X-1",
                "nodes": (1..=5).map(workspace).collect::<Vec<_>>(),
            }],
        }))
        .unwrap()
    }

    /// The service's work for one focus change; run with `--release -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement: not a check"]
    fn bench_snapshot_after_a_focus_change() {
        let tree = thirty_windows();
        let workspaces: Vec<WorkspaceReply> = (1..=5)
            .map(|n| WorkspaceReply {
                id: n * 100,
                name: n.to_string(),
                num: i32::try_from(n).unwrap(),
                output: "X-1".into(),
                ..WorkspaceReply::default()
            })
            .collect();
        let mut history = History::seed(&tree);
        let rounds = 20_000u32;
        let started = std::time::Instant::now();
        for round in 0..rounds {
            history.focus(WindowId(
                i64::from(round % 5 + 1) * 100 + i64::from(round % 6) + 1,
            ));
            let state = snapshot(&tree, &workspaces, &history);
            std::hint::black_box(&state);
        }
        println!(
            "BENCH snapshot, 30 windows: {:?}",
            started.elapsed() / rounds
        );
    }

    #[test]
    fn window_titles_and_app_ids_are_bounded_and_cleaned() {
        let long = "t".repeat(100_000);
        let tree: Node = reply::parse(
            "get_tree",
            format!(
                r#"{{"id": 1, "type": "root", "nodes": [{{"id": 2, "type": "output", "name": "X-1", "nodes": [
                    {{"id": 3, "type": "workspace", "name": "1", "nodes": [
                        {{"id": 4, "pid": 7, "app_id": "x\u202e\n{long}", "name": "a\u202eb\n{long}"}}
                    ]}}
                ]}}]}}"#
            )
            .as_bytes(),
        )
        .unwrap();
        let state = snapshot(&tree, &[], &History::default());
        let window = &state.windows[0];
        assert_eq!(window.app_id.chars().count(), MAX_NAME_CHARS);
        assert!(window.app_id.starts_with("x t"));
        assert!(window.title.starts_with("ab t"));
        assert!(!window.title.contains(['\u{202e}', '\n']));
    }
}
