//! The sway backend of the `Compositor` global: the state projected from the same reads as
//! the `Sway` view, and the sway commands its [`Command`]s become.

use std::collections::HashMap;

use atria_compositor::xkb::Registry;
use atria_compositor::{
    Command, CompositorState, KeyboardLayout, Window, WindowId, Workspace, WorkspaceId,
};

use crate::reply::{InputReply, Node};
use crate::state::{self, Snapshot};
use crate::tree;

/// What a window without a `foreign_toplevel_identifier` (sway before 1.11) is called, followed by
/// its container id. An identifier is hexadecimal, so no `CaptureWindow` has such an id.
const OWN_ID: &str = "sway:";

/// The id a window has on `Compositor`.
fn window_id(window: &state::Window) -> WindowId {
    WindowId(
        window
            .identifier
            .clone()
            .unwrap_or_else(|| format!("{OWN_ID}{}", window.id.0)),
    )
}

/// The `Compositor` state of sway's: the windows outside the scratchpad in the focus order, the
/// workspaces with the windows on each, and the layouts of the keyboards `inputs` lists, named
/// through `registry`.
pub(crate) fn project(
    state: &Snapshot,
    inputs: &[InputReply],
    registry: &Registry,
) -> CompositorState {
    let (keyboard_layouts, keyboard_layout) = keyboard(inputs, registry);
    let ids: HashMap<i64, WindowId> = state
        .windows
        .iter()
        .map(|window| (window.id.0, window_id(window)))
        .collect();
    CompositorState {
        windows: state
            .windows
            .iter()
            .map(|window| Window {
                id: window_id(window),
                app_id: window.app_id.clone(),
                title: window.title.clone(),
                workspace: WorkspaceId(window.workspace.clone()),
                output: window.output.clone(),
                focused: window.focused,
                urgent: window.urgent,
                floating: window.floating,
                fullscreen: window.fullscreen,
                minimized: false,
                group: window.group.0.to_string(),
                x: window.x,
                y: window.y,
                width: window.width,
                height: window.height,
                visible: window.visible,
                z: window.z,
                own: window.own,
            })
            .collect(),
        workspaces: state
            .workspaces
            .iter()
            .map(|workspace| Workspace {
                id: WorkspaceId(workspace.name.clone()),
                name: workspace.name.clone(),
                number: workspace.number,
                output: workspace.output.clone(),
                focused: workspace.focused,
                visible: workspace.visible,
                urgent: workspace.urgent,
                front: workspace.front.and_then(|front| ids.get(&front.0)).cloned(),
                x: workspace.x,
                y: workspace.y,
                width: workspace.rect.width,
                height: workspace.rect.height,
                windows: workspace
                    .windows
                    .iter()
                    .filter_map(|window| ids.get(&window.0).cloned())
                    .collect(),
            })
            .collect(),
        keyboard_layouts,
        keyboard_layout,
    }
}

/// The layouts and the active one of the keyboard that has the most layouts, the first of them on
/// a tie. A keyboard a user set up to switch has several; a virtual one (a remapper, an on-screen
/// keyboard) has one, and it can come first in sway's list. Every keyboard has the same layouts
/// in the usual `input type:keyboard xkb_layout` configuration, which is also what a switch sets
/// alike (`command_line`), so the choice only matters for a setup that differs per keyboard.
///
/// Sway names a layout by its xkb description (`German (no dead keys)`); `registry` gives the id.
pub(crate) fn keyboard(
    inputs: &[InputReply],
    registry: &Registry,
) -> (Vec<KeyboardLayout>, Option<usize>) {
    let mut chosen: Option<&InputReply> = None;
    for input in inputs.iter().filter(|input| input.kind == "keyboard") {
        if input.xkb_layout_names.len() > chosen.map_or(0, |chosen| chosen.xkb_layout_names.len()) {
            chosen = Some(input);
        }
    }
    let Some(chosen) = chosen else {
        return (Vec::new(), None);
    };
    let active = usize::try_from(chosen.xkb_active_layout_index)
        .ok()
        .filter(|index| *index < chosen.xkb_layout_names.len());
    let layouts = chosen
        .xkb_layout_names
        .iter()
        .map(|name| registry.from_description(name))
        .collect();
    (layouts, active)
}

/// The sway command for `command`, resolved against the latest tree and the keyboard `layouts`;
/// `None` for a window that isn't in the tree any more (a `sway:` id isn't looked up), a layout
/// that isn't in `layouts`, and a workspace name that can't be quoted as one argument.
pub(crate) fn command_line(
    tree: &Node,
    layouts: &[KeyboardLayout],
    command: &Command,
) -> Option<String> {
    match command {
        Command::Focus(id) => Some(format!("[con_id={}] focus", container(tree, id)?)),
        Command::Close(id) => Some(format!("[con_id={}] kill", container(tree, id)?)),
        Command::ActivateWorkspace(id) => Some(format!(
            "workspace --no-auto-back-and-forth {}",
            quoted(&id.0)?
        )),
        Command::MoveToWorkspace(id, workspace) => Some(format!(
            "[con_id={}] move --no-auto-back-and-forth container to workspace {}",
            container(tree, id)?,
            quoted(&workspace.0)?
        )),
        Command::SetFloating(id, floating) => Some(format!(
            "[con_id={}] floating {}",
            container(tree, id)?,
            enabled(*floating)
        )),
        Command::SetFullscreen(id, fullscreen) => Some(format!(
            "[con_id={}] fullscreen {}",
            container(tree, id)?,
            enabled(*fullscreen)
        )),
        Command::SetMinimized(..) => None,
        Command::SetKeyboardLayout(id) => {
            let index = layouts.iter().position(|layout| layout.id == *id)?;
            Some(format!("input type:keyboard xkb_switch_layout {index}"))
        }
    }
}

/// The word sway's `floating` and `fullscreen` take for an absolute state.
fn enabled(on: bool) -> &'static str {
    if on { "enable" } else { "disable" }
}

/// The container id of the window `id` names.
fn container(tree: &Node, id: &WindowId) -> Option<i64> {
    if let Some(own) = id.0.strip_prefix(OWN_ID) {
        return own.parse().ok();
    }
    tree::workspaces(tree)
        .flat_map(|(_, workspace)| tree::windows(workspace))
        .find(|(node, _)| node.foreign_toplevel_identifier.as_deref() == Some(id.0.as_str()))
        .map(|(node, _)| node.id)
}

/// The words sway's `workspace` and `move ... workspace` read as an action when they stand where
/// a name does, in any case.
const WORKSPACE_KEYWORDS: [&str; 7] = [
    "next",
    "prev",
    "next_on_output",
    "prev_on_output",
    "current",
    "back_and_forth",
    "number",
];

/// `name` as one argument of a sway command: in quotes, so that a `;`, a `,` or a space in a
/// workspace's name stays part of the name and starts no command of its own. sway unescapes the
/// argument after it strips the quotes, so a backslash is written twice; an escaped quote only
/// hides the quote from its search for the end of the argument, so a quote can't be written into a
/// name: the quote that isn't in the name goes around it. `None` for a name no quoting holds: both
/// kinds of quote, a control character, and a keyword that sway would run as an action instead of
/// reading as a name.
fn quoted(name: &str) -> Option<String> {
    if name.chars().any(char::is_control)
        || WORKSPACE_KEYWORDS
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let quote = ['"', '\'']
        .into_iter()
        .find(|quote| !name.contains(*quote))?;
    Some(format!("{quote}{}{quote}", name.replace('\\', r"\\")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::History;
    use crate::reply::{self, WorkspaceReply};

    const TREE: &[u8] = include_bytes!("../tests/fixtures/tree.json");
    const WORKSPACES: &[u8] = include_bytes!("../tests/fixtures/workspaces.json");
    const INPUTS: &[u8] = include_bytes!("../tests/fixtures/inputs.json");

    fn tree() -> Node {
        reply::parse("get_tree", TREE).unwrap()
    }

    /// The projection of the recorded replies; `edit` changes the recorded tree first.
    fn recorded(edit: impl FnOnce(&mut serde_json::Value)) -> CompositorState {
        let mut json: serde_json::Value = serde_json::from_slice(TREE).unwrap();
        edit(&mut json);
        let tree: Node = serde_json::from_value(json).unwrap();
        let workspaces: Vec<WorkspaceReply> = reply::parse("get_workspaces", WORKSPACES).unwrap();
        project(
            &state::snapshot(&tree, &workspaces, &History::seed(&tree)),
            &[],
            &Registry::default(),
        )
    }

    fn window<'a>(state: &'a CompositorState, app_id: &str) -> &'a Window {
        state
            .windows
            .iter()
            .find(|window| window.app_id == app_id)
            .unwrap()
    }

    /// Removes the identifier of every window with `con_id`, as sway before 1.11 sends them.
    fn without_identifier(json: &mut serde_json::Value, con_id: i64) {
        match json {
            serde_json::Value::Object(node) => {
                if node.get("id").and_then(serde_json::Value::as_i64) == Some(con_id) {
                    node.remove("foreign_toplevel_identifier");
                }
                node.values_mut()
                    .for_each(|child| without_identifier(child, con_id));
            }
            serde_json::Value::Array(nodes) => nodes
                .iter_mut()
                .for_each(|child| without_identifier(child, con_id)),
            _ => {}
        }
    }

    #[test]
    fn a_window_is_known_by_its_toplevel_identifier() {
        let state = recorded(|_| {});
        assert_eq!(
            window(&state, "right").id,
            WindowId("d64c5d4e77d291d5588279320e5a5915".into())
        );
        assert_eq!(
            window(&state, "other").id,
            WindowId("b9696d75fc839d81dc7e0bc134041c8b".into())
        );
    }

    #[test]
    fn a_window_without_an_identifier_has_the_backends_own_id() {
        let state = recorded(|json| without_identifier(json, 6));
        assert_eq!(window(&state, "right").id, WindowId("sway:6".into()));
        assert_eq!(
            window(&state, "left").id,
            WindowId("c3de194c0ca9be6a40c62ace795b25e4".into())
        );
        let workspace = &state.workspaces[0];
        assert!(workspace.windows.contains(&WindowId("sway:6".into())));
        assert_eq!(workspace.front, Some(WindowId("sway:6".into())));
    }

    #[test]
    fn windows_come_in_focus_order_without_the_hidden_scratchpad() {
        let state = recorded(|_| {});
        let apps: Vec<_> = state.windows.iter().map(|w| w.app_id.as_str()).collect();
        assert_eq!(
            apps,
            [
                "right", "left", "float", "stack-a", "stack-b", "full", "behind", "tab-b", "tab-d",
                "tab-c", "tab-a", "other"
            ]
        );
    }

    #[test]
    fn a_scratchpad_window_that_is_shown_stays_in_the_list() {
        let state = recorded(|json| {
            json["nodes"][1]["nodes"][0]["floating_nodes"][0]["scratchpad_state"] =
                "changed".into();
        });
        assert!(state.windows.iter().any(|window| window.app_id == "float"));
        assert!(!state.windows.iter().any(|window| window.app_id == "hidden"));
    }

    #[test]
    fn a_workspace_has_its_front_window_and_its_windows_in_tree_order() {
        let state = recorded(|_| {});
        let by_name = |name: &str| state.workspaces.iter().find(|w| w.name == name).unwrap();
        let apps = |name: &str| -> Vec<&str> {
            by_name(name)
                .windows
                .iter()
                .map(|id| {
                    state
                        .windows
                        .iter()
                        .find(|window| window.id == *id)
                        .unwrap()
                        .app_id
                        .as_str()
                })
                .collect()
        };
        assert_eq!(apps("1"), ["left", "right", "float"]);
        assert_eq!(apps("5"), ["other"]);
        assert_eq!(
            by_name("1").front,
            Some(window(&state, "right").id.clone()),
            "the focused window of the focused workspace"
        );
        let workspace = by_name("2");
        assert_eq!(workspace.id, WorkspaceId("2".into()));
        assert_eq!(workspace.number, Some(2));
        assert_eq!(workspace.output, "HEADLESS-1");
        assert_eq!((workspace.width, workspace.height), (1920, 1080));
    }

    #[test]
    fn tab_groups_and_geometry_are_carried_as_strings_and_workspace_relative_boxes() {
        let state = recorded(|_| {});
        assert_eq!(window(&state, "tab-c").group, "10");
        assert_eq!(window(&state, "tab-a").group, window(&state, "tab-b").group);
        assert_eq!(window(&state, "right").group, "6");
        let right = window(&state, "right");
        assert_eq!(
            (
                right.x,
                right.y,
                right.width,
                right.height,
                right.visible,
                right.z
            ),
            (960, 25, 960, 1055, true, 1)
        );
        assert_eq!(right.workspace, WorkspaceId("1".into()));
        assert_eq!(right.output, "HEADLESS-1");
        assert!(right.focused);
        let float = window(&state, "float");
        assert!(float.floating);
        assert_eq!((float.x, float.y), (-200, -75));
        assert!(window(&state, "full").fullscreen);
        assert!(!window(&state, "tab-c").visible);
    }

    #[test]
    fn close_kills_the_container_of_a_listed_window_only() {
        let tree = tree();
        let close = |id: &str| command_line(&tree, &[], &Command::Close(WindowId(id.into())));
        assert_eq!(
            close("c3de194c0ca9be6a40c62ace795b25e4").as_deref(),
            Some("[con_id=5] kill")
        );
        assert_eq!(close("sway:12").as_deref(), Some("[con_id=12] kill"));
        assert_eq!(close("00000000000000000000000000000000"), None);
        assert_eq!(
            close("sway:5; exec evil"),
            None,
            "the id is parsed, never pasted"
        );
    }

    #[test]
    fn focus_resolves_an_identifier_and_an_own_id_to_a_container() {
        let tree = tree();
        let focus = |id: &str| command_line(&tree, &[], &Command::Focus(WindowId(id.into())));
        assert_eq!(
            focus("c3de194c0ca9be6a40c62ace795b25e4").as_deref(),
            Some("[con_id=5] focus")
        );
        assert_eq!(focus("sway:12").as_deref(), Some("[con_id=12] focus"));
        assert_eq!(focus("00000000000000000000000000000000"), None);
        assert_eq!(focus("sway:not-a-number"), None);
        assert_eq!(
            focus("8f2ca26616a83bdf2f74c228e085b26c"),
            None,
            "a window hidden in the scratchpad isn't on Compositor"
        );
    }

    #[test]
    fn a_workspace_is_activated_by_its_quoted_name() {
        let line = |name: &str| {
            command_line(
                &tree(),
                &[],
                &Command::ActivateWorkspace(WorkspaceId(name.into())),
            )
            .unwrap()
        };
        assert_eq!(line("2"), r#"workspace --no-auto-back-and-forth "2""#);
        assert_eq!(
            line("2: web"),
            r#"workspace --no-auto-back-and-forth "2: web""#
        );
    }

    #[test]
    fn a_workspace_name_cannot_start_another_command() {
        // the quote that isn't in the name goes around it, and what is inside is one argument
        assert_eq!(quoted("2: web").as_deref(), Some(r#""2: web""#));
        assert_eq!(
            quoted(r#"a"; exec evil"#).as_deref(),
            Some(r#"'a"; exec evil'"#)
        );
        assert_eq!(
            quoted("a'; exec evil, exec worse").as_deref(),
            Some(r#""a'; exec evil, exec worse""#)
        );
        // sway unescapes after it strips the quotes: a backslash is written twice
        assert_eq!(quoted(r"a\b").as_deref(), Some(r#""a\\b""#));
        assert_eq!(quoted(r"a\").as_deref(), Some(r#""a\\""#));
        // a keyword would run as an action, in any case
        assert_eq!(quoted("next"), None);
        assert_eq!(quoted("Back_And_Forth"), None);
        assert_eq!(quoted("number"), None);
        assert_eq!(quoted("number 2").as_deref(), Some(r#""number 2""#));
        // what no quoting holds is refused rather than split
        assert_eq!(quoted(r#"a"b'c; exec evil"#), None);
        assert_eq!(quoted("a\nworkspace 2"), None);
    }

    #[test]
    fn a_workspace_that_cannot_be_quoted_sends_no_command() {
        let command = Command::ActivateWorkspace(WorkspaceId(r#"a"b'c"#.into()));
        assert_eq!(command_line(&tree(), &[], &command), None);
    }

    #[test]
    fn a_window_is_moved_to_a_quoted_workspace_name() {
        let line = |id: &str, workspace: &str| {
            command_line(
                &tree(),
                &[],
                &Command::MoveToWorkspace(WindowId(id.into()), WorkspaceId(workspace.into())),
            )
        };
        let left = "c3de194c0ca9be6a40c62ace795b25e4";
        assert_eq!(
            line(left, "2: web").as_deref(),
            Some(r#"[con_id=5] move --no-auto-back-and-forth container to workspace "2: web""#)
        );
        assert_eq!(
            line("sway:12", r#"a"; exec evil"#).as_deref(),
            Some(
                r#"[con_id=12] move --no-auto-back-and-forth container to workspace 'a"; exec evil'"#
            )
        );
        assert_eq!(line(left, r#"a"b'c"#), None, "a name no quoting holds");
        assert_eq!(line("00000000000000000000000000000000", "2"), None);
    }

    #[test]
    fn floating_and_fullscreen_are_set_by_absolute_words() {
        let tree = tree();
        let left = || WindowId("c3de194c0ca9be6a40c62ace795b25e4".into());
        let line = |command| command_line(&tree, &[], &command).unwrap();
        assert_eq!(
            line(Command::SetFloating(left(), true)),
            "[con_id=5] floating enable"
        );
        assert_eq!(
            line(Command::SetFloating(left(), false)),
            "[con_id=5] floating disable"
        );
        assert_eq!(
            line(Command::SetFullscreen(left(), true)),
            "[con_id=5] fullscreen enable"
        );
        assert_eq!(
            line(Command::SetFullscreen(left(), false)),
            "[con_id=5] fullscreen disable"
        );
        let gone = WindowId("00000000000000000000000000000000".into());
        assert_eq!(
            command_line(&tree, &[], &Command::SetFloating(gone.clone(), true)),
            None
        );
        assert_eq!(
            command_line(&tree, &[], &Command::SetFullscreen(gone, true)),
            None
        );
    }

    #[test]
    fn the_keyboard_layout_is_switched_on_every_keyboard_by_the_index_of_its_id() {
        let layouts = [layout("us", "English (US)"), layout("de", "German")];
        let line =
            |id: &str| command_line(&tree(), &layouts, &Command::SetKeyboardLayout(id.into()));
        assert_eq!(
            line("de").as_deref(),
            Some("input type:keyboard xkb_switch_layout 1")
        );
        assert_eq!(
            line("us").as_deref(),
            Some("input type:keyboard xkb_switch_layout 0")
        );
        assert_eq!(line("fr"), None);
    }

    fn layout(id: &str, name: &str) -> KeyboardLayout {
        KeyboardLayout {
            id: id.into(),
            name: name.into(),
        }
    }

    const EVDEV: &str = "<layoutList><layout><configItem><name>us</name><description>English (US)</description></configItem></layout><layout><configItem><name>de</name><description>German</description></configItem></layout></layoutList>";

    fn inputs() -> Vec<InputReply> {
        reply::parse("get_inputs", INPUTS).unwrap()
    }

    #[test]
    fn the_layouts_are_those_of_the_keyboard_with_the_most_of_them() {
        // the virtual keyboard with one layout comes first and loses; the two real ones tie, and
        // the first of them wins, with its active layout
        assert_eq!(
            keyboard(&inputs(), &Registry::parse(EVDEV)),
            (
                vec![layout("us", "English (US)"), layout("de", "German")],
                Some(1)
            )
        );
    }

    #[test]
    fn a_description_the_registry_doesnt_know_is_its_own_id() {
        assert_eq!(
            keyboard(&inputs(), &Registry::default()).0,
            [
                layout("English (US)", "English (US)"),
                layout("German", "German")
            ]
        );
    }

    #[test]
    fn without_a_keyboard_with_layouts_there_are_none_and_no_active_one() {
        let touchpad: Vec<InputReply> = inputs()
            .into_iter()
            .filter(|input| input.kind == "touchpad")
            .collect();
        assert_eq!(
            keyboard(&touchpad, &Registry::default()),
            (Vec::new(), None)
        );
        assert_eq!(keyboard(&[], &Registry::default()), (Vec::new(), None));
    }

    #[test]
    fn an_active_index_sway_doesnt_know_or_out_of_range_is_unknown() {
        for index in [-1, 2, 99] {
            let mut inputs = inputs();
            inputs[1].xkb_active_layout_index = index;
            assert_eq!(keyboard(&inputs, &Registry::default()).1, None, "{index}");
        }
    }
}
