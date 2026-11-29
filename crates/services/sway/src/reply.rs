//! The parts of sway's replies and events this crate reads, shaped as sway sends them. Missing
//! fields take their defaults and unknown ones are ignored. The state the service publishes is
//! built from them in the state module; nothing here is public.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};

use crate::Error;
use crate::state::{Rect, WindowId};

/// A node of `get_tree`: the root, an output, a workspace, a container, or a window.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Node {
    pub(crate) id: i64,
    #[serde(rename = "type")]
    pub(crate) kind: NodeKind,
    /// The title of a window; the name of an output or workspace.
    pub(crate) name: Option<String>,
    pub(crate) layout: Layout,
    pub(crate) rect: Rect,
    pub(crate) focused: bool,
    pub(crate) urgent: bool,
    /// The ids of the children, tiled and floating, most recently focused first.
    pub(crate) focus: Vec<i64>,
    pub(crate) nodes: Vec<Node>,
    /// Only workspaces have floating children.
    pub(crate) floating_nodes: Vec<Node>,
    /// 0 none, 1 on its workspace, 2 global. Workspaces always report 1.
    pub(crate) fullscreen_mode: u32,
    /// Only windows have a pid.
    pub(crate) pid: Option<i64>,
    /// Wayland windows only.
    pub(crate) app_id: Option<String>,
    /// `none`, or `fresh`/`changed` for a window that belongs to the scratchpad, shown or not.
    pub(crate) scratchpad_state: Option<String>,
    /// The window's `ext-foreign-toplevel-list` identifier; sway 1.11 and later, Wayland and X11
    /// windows alike once they are mapped.
    pub(crate) foreign_toplevel_identifier: Option<String>,
    /// X11 windows only.
    pub(crate) window_properties: Option<WindowProperties>,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NodeKind {
    Output,
    Workspace,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Layout {
    Tabbed,
    Stacked,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct WindowProperties {
    pub(crate) class: Option<String>,
}

impl Node {
    /// Sets the title of the window `id` below this node; `false` when there is none.
    pub(crate) fn set_title(&mut self, id: i64, title: String) -> bool {
        if self.id == id {
            self.name = Some(title);
            return true;
        }
        self.nodes
            .iter_mut()
            .chain(&mut self.floating_nodes)
            .any(|child| child.set_title(id, title.clone()))
    }

    pub(crate) fn is_window(&self) -> bool {
        self.pid.is_some()
    }

    pub(crate) fn is_tabbed_or_stacked(&self) -> bool {
        matches!(self.layout, Layout::Tabbed | Layout::Stacked)
    }

    /// The child shown in front: the most recently focused one, for a tabbed or stacked container.
    pub(crate) fn front(&self) -> Option<&Node> {
        self.focus
            .iter()
            .find_map(|id| self.nodes.iter().find(|child| child.id == *id))
            .or_else(|| self.nodes.first())
    }
}

/// An entry of `get_workspaces`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct WorkspaceReply {
    pub(crate) id: i64,
    pub(crate) name: String,
    /// -1 when the name doesn't start with a number.
    pub(crate) num: i32,
    pub(crate) output: String,
    pub(crate) focused: bool,
    pub(crate) visible: bool,
    pub(crate) urgent: bool,
    pub(crate) rect: Rect,
}

/// An entry of `get_inputs`. Only keyboards have layouts.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct InputReply {
    #[serde(rename = "type", deserialize_with = "null_as_default")]
    pub(crate) kind: String,
    /// The layouts' names in the order of the keyboard's `xkb_layout`, as xkb describes them; a
    /// name sway sends as `null` is empty, so the indices stay.
    #[serde(deserialize_with = "layout_names")]
    pub(crate) xkb_layout_names: Vec<String>,
    /// -1 when sway doesn't know.
    #[serde(deserialize_with = "layout_index")]
    pub(crate) xkb_active_layout_index: i64,
}

// a virtual keyboard has no keymap until its client sends one, and sway reports its xkb fields as
// `null` until then: one such device must not fail the whole reply
fn null_as_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn layout_names<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let names: Option<Vec<Option<String>>> = Option::deserialize(deserializer)?;
    Ok(names
        .unwrap_or_default()
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect())
}

fn layout_index<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Ok(Option::<i64>::deserialize(deserializer)?.unwrap_or(-1))
}

/// An entry of `get_outputs`. Disabled outputs lack most fields.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct OutputReply {
    pub(crate) name: String,
    pub(crate) make: String,
    pub(crate) model: String,
    pub(crate) serial: String,
    pub(crate) active: bool,
    pub(crate) focused: bool,
    pub(crate) rect: Rect,
    pub(crate) scale: Option<f64>,
    /// `normal`, `90`, `180`, `270`, `flipped`, `flipped-90`, `flipped-180`, `flipped-270`.
    pub(crate) transform: Option<String>,
    pub(crate) current_mode: Option<ModeReply>,
    /// A VR headset or the like, which sway leaves to its client.
    pub(crate) non_desktop: bool,
    /// Since sway 1.9; `dpms` before.
    pub(crate) power: Option<bool>,
    pub(crate) dpms: Option<bool>,
    pub(crate) current_workspace: Option<String>,
}

/// An output's mode: its size in pixels and its refresh rate in millihertz.
#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(default)]
pub(crate) struct ModeReply {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) refresh: i32,
}

/// The reply to `get_binding_state`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct BindingState {
    pub(crate) name: String,
}

/// The outcome of one command of a `run_command` request.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct CommandOutcome {
    pub(crate) success: bool,
    pub(crate) error: Option<String>,
}

/// The reply to `subscribe`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Subscribed {
    pub(crate) success: bool,
}

/// An event of the kinds this crate subscribes to, with what the service needs from it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Workspace,
    Output,
    /// A keyboard's layout, or an input device, changed or came or went; the inputs are read
    /// again.
    Input,
    /// The binding mode changed; its name is read again.
    Mode,
    Window {
        change: WindowChange,
        id: WindowId,
        /// The new title of a `title` change, which says it without a read of the tree.
        title: Option<String>,
    },
    /// The command of the binding that ran.
    Binding(String),
    Shutdown,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WindowChange {
    Focus,
    Close,
    Title,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct WindowEvent {
    change: WindowChange,
    container: Container,
}

#[derive(Deserialize)]
struct Container {
    id: i64,
    name: Option<String>,
}

#[derive(Deserialize)]
struct BindingEvent {
    binding: Binding,
}

#[derive(Deserialize)]
struct Binding {
    command: String,
}

/// Parses the payload of an event, given its type without the event bit. `None` for types this
/// crate doesn't subscribe to.
pub(crate) fn event(kind: u32, payload: &[u8]) -> Result<Option<Event>, Error> {
    // workspace, output and mode payloads aren't needed: the service reads the state again
    Ok(Some(match kind {
        0 => Event::Workspace,
        1 => Event::Output,
        2 => Event::Mode,
        3 => {
            let window: WindowEvent = parse("window event", payload)?;
            let title = match window.change {
                WindowChange::Title => window.container.name,
                _ => None,
            };
            Event::Window {
                change: window.change,
                id: WindowId(window.container.id),
                title,
            }
        }
        21 => Event::Input,
        5 => Event::Binding(
            parse::<BindingEvent>("binding event", payload)?
                .binding
                .command,
        ),
        6 => Event::Shutdown,
        _ => return Ok(None),
    }))
}

/// What a binding asks of the shell: the rest of `nop atria <rest>`, or `None` for every other
/// binding.
pub(crate) fn shell_binding(command: &str) -> Option<&str> {
    let rest = command
        .trim_start()
        .strip_prefix("nop ")?
        .trim_start()
        .strip_prefix("atria ")?
        .trim();
    (!rest.is_empty()).then_some(rest)
}

/// Parses a payload. An Xwayland title is Latin-1 and sway passes it on as it is, so bytes that
/// aren't UTF-8 are replaced rather than failing the whole read.
pub(crate) fn parse<T: DeserializeOwned>(
    message: &'static str,
    payload: &[u8],
) -> Result<T, Error> {
    serde_json::from_str(&String::from_utf8_lossy(payload))
        .map_err(|source| Error::Parse { message, source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    const BINDING: &[u8] = include_bytes!("../tests/fixtures/binding-event.json");
    const FOCUS: &[u8] = include_bytes!("../tests/fixtures/window-focus-event.json");
    const CLOSE: &[u8] = include_bytes!("../tests/fixtures/window-close-event.json");

    #[test]
    fn window_events_carry_their_change_and_window() {
        assert_eq!(
            event(3, FOCUS).unwrap(),
            Some(Event::Window {
                change: WindowChange::Focus,
                id: WindowId(5),
                title: None
            })
        );
        assert_eq!(
            event(3, CLOSE).unwrap(),
            Some(Event::Window {
                change: WindowChange::Close,
                id: WindowId(20),
                title: None
            })
        );
    }

    #[test]
    fn a_title_change_carries_the_new_title_and_other_changes_are_kept_apart() {
        let title = br#"{"change": "title", "container": {"id": 7, "name": "new"}}"#;
        assert_eq!(
            event(3, title).unwrap(),
            Some(Event::Window {
                change: WindowChange::Title,
                id: WindowId(7),
                title: Some("new".into())
            })
        );
        let untitled = br#"{"change": "title", "container": {"id": 7}}"#;
        assert_eq!(
            event(3, untitled).unwrap(),
            Some(Event::Window {
                change: WindowChange::Title,
                id: WindowId(7),
                title: None
            })
        );
        let other = br#"{"change": "new", "container": {"id": 7, "name": "kept out"}}"#;
        assert_eq!(
            event(3, other).unwrap(),
            Some(Event::Window {
                change: WindowChange::Other,
                id: WindowId(7),
                title: None
            })
        );
    }

    #[test]
    fn a_binding_event_carries_its_command() {
        assert_eq!(
            event(5, BINDING).unwrap(),
            Some(Event::Binding("nop atria call x".to_owned()))
        );
    }

    #[test]
    fn workspace_output_and_shutdown_events_need_no_payload() {
        assert_eq!(event(0, b"").unwrap(), Some(Event::Workspace));
        assert_eq!(event(1, b"").unwrap(), Some(Event::Output));
        assert_eq!(event(6, b"").unwrap(), Some(Event::Shutdown));
        assert_eq!(event(7, b"").unwrap(), None);
    }

    #[test]
    fn a_keyboard_without_a_keymap_yet_reads_as_one_without_layouts() {
        let inputs: Vec<InputReply> = parse(
            "get_inputs",
            br#"[
                {"identifier": "0:0:virtual", "type": "keyboard", "xkb_active_layout_name": null,
                 "xkb_layout_names": [null], "xkb_active_layout_index": null},
                {"identifier": "0:0:other", "type": null, "xkb_layout_names": null},
                {"identifier": "1:1:kbd", "type": "keyboard", "xkb_active_layout_name": "German",
                 "xkb_layout_names": ["English (US)", "German"], "xkb_active_layout_index": 1}
            ]"#,
        )
        .unwrap();
        assert_eq!(inputs[0].xkb_layout_names, [""]);
        assert_eq!(inputs[0].xkb_active_layout_index, -1);
        assert!(inputs[1].kind.is_empty() && inputs[1].xkb_layout_names.is_empty());
        assert_eq!(inputs[2].xkb_layout_names, ["English (US)", "German"]);
        assert_eq!(inputs[2].xkb_active_layout_index, 1);
    }

    #[test]
    fn an_input_event_needs_no_payload() {
        assert_eq!(event(21, b"").unwrap(), Some(Event::Input));
    }

    #[test]
    fn a_malformed_event_is_an_error() {
        assert_matches!(
            event(3, br#"{"change": "focus"}"#),
            Err(Error::Parse {
                message: "window event",
                ..
            })
        );
    }

    #[test]
    fn only_nop_atria_bindings_reach_the_shell() {
        assert_eq!(shell_binding("nop atria call x"), Some("call x"));
        assert_eq!(
            shell_binding("nop atria call switcher-next"),
            Some("call switcher-next")
        );
        assert_eq!(shell_binding("nop atria  call x "), Some("call x"));
        assert_eq!(shell_binding("nop atria"), None);
        assert_eq!(shell_binding("nop atria "), None);
        assert_eq!(shell_binding("nop atriax call x"), None);
        assert_eq!(shell_binding("nop other call x"), None);
        assert_eq!(shell_binding("exec atria msg call x"), None);
        assert_eq!(shell_binding("focus left"), None);
    }
}
