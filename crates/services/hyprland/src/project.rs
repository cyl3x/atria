//! Hyprland's replies projected onto the `Compositor` state, field by field as the shape's docs
//! say: ids, the focus order, geometry relative to a workspace's area, which windows are drawn,
//! and the commands' targets.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use atria_compositor::{CompositorState, Window, WindowId, Workspace, WorkspaceId};
use atria_core::{MAX_NAME_CHARS, bounded_line};

use crate::command::Selector;
use crate::reply::{Address, Client, Identity, Monitor, WorkspaceReply};
use crate::view::{HyprlandSpecialWorkspace, HyprlandWindow};

/// `j/clients`, `j/workspaces` and `j/monitors`, as the last read left them.
#[derive(Debug, Default)]
pub(crate) struct Replies {
    pub(crate) clients: Vec<Client>,
    pub(crate) workspaces: Vec<WorkspaceReply>,
    pub(crate) monitors: Vec<Monitor>,
}

/// The state, and what a command's ids stand for.
#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    pub(crate) state: CompositorState,
    /// The address of each listed window.
    pub(crate) windows: HashMap<WindowId, Address>,
    /// How to select each listed workspace.
    pub(crate) workspaces: HashMap<WorkspaceId, Selector>,
    /// The special workspaces that have windows or are shown, by name.
    pub(crate) special: Vec<HyprlandSpecialWorkspace>,
    /// The address of each window of a special workspace, shown or hidden.
    pub(crate) special_windows: HashMap<WindowId, Address>,
}

/// A workspace's area in logical pixels: its monitor's, without the edges layer surfaces reserve.
#[derive(Debug, Clone, Copy, Default)]
struct Area {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

struct MonitorView<'a> {
    monitor: &'a Monitor,
    area: Area,
    active: Option<Identity>,
    special: Option<Identity>,
}

impl<'a> MonitorView<'a> {
    fn new(monitor: &'a Monitor) -> Self {
        Self {
            monitor,
            area: area(monitor),
            active: monitor.active_workspace.identity(),
            special: monitor.special_workspace.identity(),
        }
    }
}

/// The monitor's logical rectangle, the physical size over the scale with width and height swapped
/// for a rotation by 90° or 270° (`wl_output.transform` 1, 3, 5 and 7), less the reserved edges.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a monitor's size in pixels is far below i32::MAX"
)]
fn area(monitor: &Monitor) -> Area {
    let scale = if monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    let (width, height) = if monitor.transform & 1 == 1 {
        (monitor.height, monitor.width)
    } else {
        (monitor.width, monitor.height)
    };
    let logical = |pixels: i32| (f64::from(pixels) / scale).round() as i32;
    let [left, top, right, bottom] = monitor.reserved;
    Area {
        x: monitor.x.saturating_add(left),
        y: monitor.y.saturating_add(top),
        width: logical(width)
            .saturating_sub(left)
            .saturating_sub(right)
            .max(0),
        height: logical(height)
            .saturating_sub(top)
            .saturating_sub(bottom)
            .max(0),
    }
}

struct RegularWorkspace<'a> {
    reply: &'a WorkspaceReply,
    identity: Identity,
    selector: Selector,
}

fn selector(identity: &Identity) -> Option<Selector> {
    match identity {
        Identity::Numbered(number) => Some(Selector::Number(*number)),
        Identity::Named(name) => Some(Selector::Name(name.clone())),
        Identity::Special(_) => None,
    }
}

/// How a window is stacked and listed: tiled windows, then floating ones, then those of a shown
/// special workspace, which Hyprland draws over everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Tiled,
    Floating,
    Special,
}

struct Entry<'a> {
    client: &'a Client,
    address: Address,
    id: WindowId,
    /// The regular workspace it is drawn on: its own, or the one a special workspace covers.
    workspace: Identity,
    layer: Layer,
    monitor: Option<&'a MonitorView<'a>>,
    fullscreen: bool,
    /// Its place in the stacking order of its workspace, set by [`arrange`].
    z: Cell<i32>,
}

impl Entry<'_> {
    fn position(&self) -> (Layer, i32, i32) {
        let [x, y] = self.client.at;
        (self.layer, y, x)
    }

    /// Hyprland keeps no stacking order: tiled windows don't overlap, so by position, and floating
    /// ones are taken to be stacked as they were focused, the most recent on top.
    fn stacking(&self) -> (Layer, i64, i32, i32) {
        let [x, y] = self.client.at;
        match self.layer {
            Layer::Tiled => (self.layer, i64::from(y), x, 0),
            Layer::Floating | Layer::Special => {
                let age = if self.client.focus_history < 0 {
                    i64::MAX
                } else {
                    self.client.focus_history
                };
                (self.layer, age.saturating_neg(), 0, 0)
            }
        }
    }
}

/// Hyprland's regular workspaces: numbered ones by number, then the named ones as Hyprland lists
/// them.
fn regular_workspaces(replies: &Replies) -> Vec<RegularWorkspace<'_>> {
    let mut regular: Vec<RegularWorkspace<'_>> = replies
        .workspaces
        .iter()
        .filter_map(|reply| {
            let identity = reply.identity()?;
            Some(RegularWorkspace {
                reply,
                selector: selector(&identity)?,
                identity,
            })
        })
        .collect();
    regular.sort_by_key(|workspace| match workspace.identity {
        Identity::Numbered(number) => (false, number),
        Identity::Named(_) | Identity::Special(_) => (true, 0),
    });
    regular
}

/// The listed windows: the mapped ones, and the windows of a special workspace only while a
/// monitor shows it.
fn entries<'a>(
    replies: &'a Replies,
    monitors: &'a [MonitorView<'a>],
    regular: &[RegularWorkspace<'_>],
) -> Vec<Entry<'a>> {
    let mut entries = Vec::new();
    for client in replies.clients.iter().filter(|client| client.mapped) {
        // 0.54 is the first version with an identifier, and the service refuses older ones
        if client.stable_id.is_empty() {
            continue;
        }
        let (Some(address), Some(own)) =
            (Address::parse(&client.address), client.workspace.identity())
        else {
            continue;
        };
        let (workspace, layer, monitor) = if matches!(own, Identity::Special(_)) {
            let Some(monitor) = monitors
                .iter()
                .find(|view| view.special.as_ref() == Some(&own))
            else {
                // a special workspace that no monitor shows is hidden, like the scratchpad's
                continue;
            };
            let Some(covered) = monitor.active.clone() else {
                continue;
            };
            (covered, Layer::Special, Some(monitor))
        } else {
            let monitor = regular
                .iter()
                .find(|workspace| workspace.identity == own)
                .and_then(|workspace| {
                    monitors
                        .iter()
                        .find(|view| view.monitor.name == workspace.reply.monitor)
                })
                .or_else(|| {
                    monitors
                        .iter()
                        .find(|view| view.monitor.id == client.monitor)
                });
            let layer = if client.floating {
                Layer::Floating
            } else {
                Layer::Tiled
            };
            (own, layer, monitor)
        };
        entries.push(Entry {
            client,
            address,
            id: WindowId(client.stable_id.to_ascii_lowercase()),
            workspace,
            layer,
            monitor,
            fullscreen: client.fullscreen & 2 != 0,
            z: Cell::new(0),
        });
    }
    entries
}

/// The entries of each workspace in the order a workspace lists them. Sets each entry's place in
/// the stacking order of its workspace.
fn arrange<'a>(entries: &'a [Entry<'a>]) -> HashMap<&'a Identity, Vec<&'a Entry<'a>>> {
    let mut by_workspace: HashMap<&Identity, Vec<&Entry<'_>>> = HashMap::new();
    for entry in entries {
        by_workspace
            .entry(&entry.workspace)
            .or_default()
            .push(entry);
    }
    for listed in by_workspace.values_mut() {
        listed.sort_by_key(|entry| entry.stacking());
        for (place, entry) in listed.iter().enumerate() {
            entry.z.set(i32::try_from(place).unwrap_or(i32::MAX));
        }
        listed.sort_by_key(|entry| entry.position());
    }
    by_workspace
}

/// What decides whether a window is drawn, per workspace.
struct Drawn<'a> {
    /// The workspaces a monitor shows.
    shown: HashSet<&'a Identity>,
    /// The workspaces with a fullscreen window.
    covered: HashSet<&'a Identity>,
}

impl Drawn<'_> {
    fn of<'a>(monitors: &'a [MonitorView<'_>], entries: &'a [Entry<'_>]) -> Drawn<'a> {
        Drawn {
            shown: monitors
                .iter()
                .filter_map(|view| view.active.as_ref())
                .collect(),
            covered: entries
                .iter()
                .filter(|entry| entry.fullscreen && entry.layer != Layer::Special)
                .map(|entry| &entry.workspace)
                .collect(),
        }
    }

    /// On a shown workspace, not a background tab, and not under a fullscreen window.
    fn visible(&self, entry: &Entry<'_>) -> bool {
        let special = entry.layer == Layer::Special;
        (special || self.shown.contains(&entry.workspace))
            && !entry.client.hidden
            && (special || entry.fullscreen || !self.covered.contains(&entry.workspace))
    }
}

/// What a window's row needs besides the window.
struct Row<'a> {
    drawn: &'a Drawn<'a>,
    active: Option<Address>,
    urgent: &'a HashSet<Address>,
}

fn window(entry: &Entry<'_>, group: String, row: &Row<'_>) -> Option<Window> {
    let area = entry.monitor.map(|view| view.area).unwrap_or_default();
    let [x, y] = entry.client.at;
    let [width, height] = entry.client.size;
    Some(Window {
        id: entry.id.clone(),
        app_id: bounded_line(entry.client.class.as_str(), MAX_NAME_CHARS),
        title: bounded_line(entry.client.title.as_str(), MAX_NAME_CHARS),
        workspace: selector(&entry.workspace)?.id(),
        output: entry
            .monitor
            .map(|view| view.monitor.name.clone())
            .unwrap_or_default(),
        focused: row.active == Some(entry.address),
        urgent: row.urgent.contains(&entry.address),
        floating: entry.client.floating,
        fullscreen: entry.fullscreen,
        minimized: false,
        group,
        x: x.saturating_sub(area.x),
        y: y.saturating_sub(area.y),
        width,
        height,
        visible: row.drawn.visible(entry),
        z: entry.z.get(),
        own: atria_compositor::is_shell_process(entry.client.pid),
    })
}

fn workspace(
    workspace: &RegularWorkspace<'_>,
    monitors: &[MonitorView<'_>],
    members: &[&Entry<'_>],
    all: &[Entry<'_>],
    urgent: &HashSet<Address>,
) -> Workspace {
    let view = monitors
        .iter()
        .find(|view| view.monitor.name == workspace.reply.monitor);
    let area = view.map(|view| view.area).unwrap_or_default();
    // the reserved left and top edges: a window's `at` is relative to the monitor's layout origin
    let origin = view.map_or((0, 0), |view| {
        (
            area.x.saturating_sub(view.monitor.x),
            area.y.saturating_sub(view.monitor.y),
        )
    });
    let shown_by = || {
        monitors
            .iter()
            .filter(|view| view.active.as_ref() == Some(&workspace.identity))
    };
    Workspace {
        id: workspace.selector.id(),
        name: workspace.reply.name.clone(),
        number: match workspace.identity {
            Identity::Numbered(number) => i32::try_from(number).ok(),
            Identity::Named(_) | Identity::Special(_) => None,
        },
        output: workspace.reply.monitor.clone(),
        focused: shown_by().any(|view| view.monitor.focused),
        visible: shown_by().next().is_some(),
        urgent: members.iter().any(|entry| urgent.contains(&entry.address)),
        front: Address::parse(&workspace.reply.lastwindow).and_then(|last| {
            all.iter()
                .find(|entry| entry.address == last)
                .map(|entry| entry.id.clone())
        }),
        x: origin.0,
        y: origin.1,
        width: area.width,
        height: area.height,
        windows: members.iter().map(|entry| entry.id.clone()).collect(),
    }
}

/// The special workspaces that have windows or that a monitor shows, by name, and their windows'
/// addresses. A hidden one is listed here only; `entries` leaves its windows out of `Compositor`.
fn special_workspaces(
    replies: &Replies,
    monitors: &[MonitorView<'_>],
    urgent: &HashSet<Address>,
) -> (Vec<HyprlandSpecialWorkspace>, HashMap<WindowId, Address>) {
    let mut clients: Vec<(&Client, Address, String)> = replies
        .clients
        .iter()
        .filter(|client| client.mapped && !client.stable_id.is_empty())
        .filter_map(|client| {
            let Some(Identity::Special(key)) = client.workspace.identity() else {
                return None;
            };
            Some((client, Address::parse(&client.address)?, key))
        })
        .collect();
    // the most recently focused first, windows that never had the focus last
    clients.sort_by_key(|(client, ..)| {
        Some(client.focus_history)
            .filter(|history| *history >= 0)
            .map_or((true, 0), |history| (false, history))
    });
    let mut rows: Vec<HyprlandSpecialWorkspace> = Vec::new();
    let mut addresses = HashMap::new();
    for (client, address, key) in clients {
        let name = key.strip_prefix("special:").unwrap_or(&key);
        let id = client.stable_id.to_ascii_lowercase();
        addresses.insert(WindowId(id.clone()), address);
        let window = HyprlandWindow {
            id,
            app_id: bounded_line(client.class.as_str(), MAX_NAME_CHARS),
            title: bounded_line(client.title.as_str(), MAX_NAME_CHARS),
            floating: client.floating,
            urgent: urgent.contains(&address),
        };
        if let Some(row) = rows.iter_mut().find(|row| row.id == name) {
            row.windows.push(window);
        } else {
            let own = Identity::Special(key.clone());
            let output = monitors
                .iter()
                .find(|view| view.special.as_ref() == Some(&own))
                .map(|view| view.monitor.name.clone())
                .unwrap_or_default();
            rows.push(HyprlandSpecialWorkspace {
                id: name.to_owned(),
                shown: !output.is_empty(),
                output,
                windows: vec![window],
            });
        }
    }
    // one a monitor shows has a row without windows, so it can be told to hide
    for view in monitors {
        if let Some(Identity::Special(key)) = &view.special {
            let name = key.strip_prefix("special:").unwrap_or(key);
            if !rows.iter().any(|row| row.id == name) {
                rows.push(HyprlandSpecialWorkspace {
                    id: name.to_owned(),
                    output: view.monitor.name.clone(),
                    shown: true,
                    windows: Vec::new(),
                });
            }
        }
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    (rows, addresses)
}

/// The `Compositor` state of `replies`. `active` is the window that has the focus and `urgent` the
/// windows that asked for attention, which Hyprland tells only by events.
pub(crate) fn project(
    replies: &Replies,
    active: Option<Address>,
    urgent: &HashSet<Address>,
) -> Snapshot {
    let monitors: Vec<MonitorView<'_>> = replies
        .monitors
        .iter()
        .filter(|monitor| !monitor.disabled)
        .map(MonitorView::new)
        .collect();
    let regular = regular_workspaces(replies);
    let entries = entries(replies, &monitors, &regular);
    let listed = arrange(&entries);
    let drawn = Drawn::of(&monitors, &entries);
    let by_address: HashMap<Address, &Client> = replies
        .clients
        .iter()
        .filter_map(|client| Some((Address::parse(&client.address)?, client)))
        .collect();

    // the most recently focused first, windows that never had the focus last
    let mut focus_order: Vec<&Entry<'_>> = entries.iter().collect();
    focus_order.sort_by_key(|entry| {
        Some(entry.client.focus_history)
            .filter(|history| *history >= 0)
            .map_or((true, 0), |history| (false, history))
    });
    let windows: Vec<Window> = focus_order
        .iter()
        .filter_map(|entry| {
            // the tabs of a group share the id of its first window
            let group = entry
                .client
                .grouped
                .first()
                .and_then(|first| by_address.get(&Address::parse(first)?))
                .map_or_else(
                    || entry.id.0.clone(),
                    |first| first.stable_id.to_ascii_lowercase(),
                );
            let row = Row {
                drawn: &drawn,
                active,
                urgent,
            };
            window(entry, group, &row)
        })
        .collect();

    let workspaces: Vec<Workspace> = regular
        .iter()
        .map(|regular| {
            let members = listed.get(&regular.identity).map_or(&[][..], Vec::as_slice);
            workspace(regular, &monitors, members, &entries, urgent)
        })
        .collect();

    let (special, special_windows) = special_workspaces(replies, &monitors, urgent);
    Snapshot {
        special,
        special_windows,
        windows: entries
            .iter()
            .map(|entry| (entry.id.clone(), entry.address))
            .collect(),
        workspaces: regular
            .iter()
            .map(|workspace| (workspace.selector.id(), workspace.selector.clone()))
            .collect(),
        state: CompositorState {
            windows,
            workspaces,
            ..CompositorState::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::reply;

    // The fixtures are derived from the JSON writers of Hyprland's source (0.55.4's
    // `src/debug/HyprCtl.cpp`, 0.57.2's `src/ipc/s1/Commands.cpp`), not recorded: no Hyprland ran
    // in this repository's sessions (docs/testing.md). Both describe one scene: DP-1 (1920x1080,
    // 30 reserved at the top) shows workspace 1 with a tile, a group of two tabs and a floating
    // window; workspace 2 and the named workspace `web` are on DP-1 but hidden; eDP-1 (2880x1800
    // at scale 2) shows workspace 3 with a fullscreen window over a tiled one; `special:scratch`
    // has one floating window and no monitor shows it.
    const CLIENTS_55: &str = include_str!("../tests/fixtures/0.55/clients.json");
    const WORKSPACES_55: &str = include_str!("../tests/fixtures/0.55/workspaces.json");
    const MONITORS_55: &str = include_str!("../tests/fixtures/0.55/monitors.json");
    const CLIENTS_57: &str = include_str!("../tests/fixtures/0.57/clients.json");
    const WORKSPACES_57: &str = include_str!("../tests/fixtures/0.57/workspaces.json");
    const MONITORS_57: &str = include_str!("../tests/fixtures/0.57/monitors.json");

    /// The replies as JSON, to edit before they are read.
    struct Scene {
        clients: Value,
        workspaces: Value,
        monitors: Value,
    }

    impl Scene {
        fn new(clients: &str, workspaces: &str, monitors: &str) -> Self {
            Self {
                clients: serde_json::from_str(clients).unwrap(),
                workspaces: serde_json::from_str(workspaces).unwrap(),
                monitors: serde_json::from_str(monitors).unwrap(),
            }
        }

        fn v055() -> Self {
            Self::new(CLIENTS_55, WORKSPACES_55, MONITORS_55)
        }

        fn v057() -> Self {
            Self::new(CLIENTS_57, WORKSPACES_57, MONITORS_57)
        }

        fn client(&mut self, stable_id: &str) -> &mut Value {
            self.clients
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|client| client["stableId"] == stable_id)
                .unwrap()
        }

        fn monitor(&mut self, name: &str) -> &mut Value {
            self.monitors
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|monitor| monitor["name"] == name)
                .unwrap()
        }

        fn workspace(&mut self, name: &str) -> &mut Value {
            self.workspaces
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|workspace| workspace["name"] == name)
                .unwrap()
        }

        fn replies(&self) -> Replies {
            Replies {
                clients: serde_json::from_value(self.clients.clone()).unwrap(),
                workspaces: serde_json::from_value(self.workspaces.clone()).unwrap(),
                monitors: serde_json::from_value(self.monitors.clone()).unwrap(),
            }
        }

        /// The projection with the focus on the group's front tab, and nothing urgent.
        fn state(&self) -> CompositorState {
            self.project(&HashSet::new()).state
        }

        fn project(&self, urgent: &HashSet<Address>) -> Snapshot {
            project(&self.replies(), Some(Address(0x5d00_00a2)), urgent)
        }
    }

    fn window<'a>(state: &'a CompositorState, id: &str) -> &'a Window {
        state
            .windows
            .iter()
            .find(|window| window.id.0 == id)
            .unwrap_or_else(|| panic!("no window {id}"))
    }

    fn workspace<'a>(state: &'a CompositorState, id: &str) -> &'a Workspace {
        state
            .workspaces
            .iter()
            .find(|workspace| workspace.id.0 == id)
            .unwrap_or_else(|| panic!("no workspace {id}"))
    }

    fn ids(ids: &[WindowId]) -> Vec<&str> {
        ids.iter().map(|id| id.0.as_str()).collect()
    }

    #[test]
    fn the_formats_of_0_55_and_0_57_make_the_same_state() {
        assert_eq!(Scene::v055().state(), Scene::v057().state());
    }

    #[test]
    fn a_window_is_known_by_its_stable_id_and_the_replies_parse_in_both_versions() {
        for scene in [Scene::v055(), Scene::v057()] {
            let state = scene.state();
            assert_eq!(
                state
                    .windows
                    .iter()
                    .map(|w| w.id.0.as_str())
                    .collect::<Vec<_>>(),
                ["1a2", "1a1", "1a4", "1a3", "1a6", "1a5", "1a7", "1a8"],
                "the most recently focused first; the unmapped window and the hidden special \
                 workspace's are not listed"
            );
            let kitty = window(&state, "1a1");
            assert_eq!(kitty.app_id, "kitty");
            assert_eq!(kitty.title, "~");
        }
    }

    #[test]
    fn a_window_of_the_shells_process_is_own() {
        for mut scene in [Scene::v055(), Scene::v057()] {
            assert!(scene.state().windows.iter().all(|w| !w.own));
            scene.client("1a1")["pid"] = json!(std::process::id());
            scene.client("1a2").as_object_mut().unwrap().remove("pid");
            let state = scene.state();
            let own: Vec<_> = state.windows.iter().filter(|w| w.own).collect();
            assert_eq!(own.len(), 1);
            assert_eq!(own[0].id.0, "1a1");
        }
    }

    #[test]
    fn a_stable_id_is_lowercase_whatever_hyprland_sent() {
        let mut scene = Scene::v057();
        scene.client("1a1")["stableId"] = json!("1A1");
        assert_eq!(window(&scene.state(), "1a1").title, "~");
    }

    #[test]
    fn only_the_active_window_is_focused() {
        let state = Scene::v057().state();
        let focused: Vec<_> = state.windows.iter().filter(|w| w.focused).collect();
        assert_eq!(focused.len(), 1);
        assert_eq!(focused[0].id.0, "1a2");
        // the history's first window isn't the active one while a layer surface has the keyboard
        let scene = Scene::v057();
        let state = project(&scene.replies(), None, &HashSet::new()).state;
        assert!(state.windows.iter().all(|window| !window.focused));
        assert!(
            state
                .workspaces
                .iter()
                .all(|workspace| workspace.front.is_some())
        );
    }

    #[test]
    fn workspaces_are_numbered_ones_by_number_then_named_ones_with_their_selectors() {
        let state = Scene::v055().state();
        let ids: Vec<_> = state.workspaces.iter().map(|w| w.id.0.as_str()).collect();
        assert_eq!(ids, ["1", "2", "3", "name:web"]);
        let web = workspace(&state, "name:web");
        assert_eq!((web.name.as_str(), web.number), ("web", None));
        let third = workspace(&state, "3");
        assert_eq!((third.name.as_str(), third.number), ("3", Some(3)));

        let mut scene = Scene::v057();
        // numbered workspaces listed after named ones, and a renamed numbered one
        scene.workspaces.as_array_mut().unwrap().reverse();
        scene.workspace("2")["name"] = json!("2: build");
        let state = scene.state();
        let ids: Vec<_> = state.workspaces.iter().map(|w| w.id.0.as_str()).collect();
        assert_eq!(ids, ["1", "2", "3", "name:web"]);
        assert_eq!(workspace(&state, "2").name, "2: build");
    }

    #[test]
    fn a_workspaces_output_visibility_and_focus_come_from_the_monitors() {
        let state = Scene::v057().state();
        let facts = |id: &str| {
            let workspace = workspace(&state, id);
            (
                workspace.output.as_str(),
                workspace.visible,
                workspace.focused,
            )
        };
        assert_eq!(facts("1"), ("DP-1", true, true));
        assert_eq!(facts("2"), ("DP-1", false, false));
        assert_eq!(facts("3"), ("eDP-1", true, false));
        assert_eq!(facts("name:web"), ("DP-1", false, false));
        let mut scene = Scene::v057();
        scene.monitor("DP-1")["focused"] = json!(false);
        scene.monitor("eDP-1")["focused"] = json!(true);
        let state = scene.state();
        assert!(!workspace(&state, "1").focused);
        assert!(workspace(&state, "3").focused);
    }

    #[test]
    fn a_workspace_lists_tiled_windows_by_position_then_floating_ones() {
        let state = Scene::v057().state();
        assert_eq!(
            ids(&workspace(&state, "1").windows),
            ["1a1", "1a2", "1a3", "1a4"]
        );
        assert_eq!(ids(&workspace(&state, "3").windows), ["1a6", "1a7"]);
        assert_eq!(ids(&workspace(&state, "name:web").windows), ["1a8"]);
        for listed in &state.workspaces {
            for id in &listed.windows {
                assert_eq!(window(&state, &id.0).workspace, listed.id);
            }
        }
    }

    #[test]
    fn front_is_the_last_window_when_it_is_listed() {
        let mut scene = Scene::v057();
        let state = scene.state();
        assert_eq!(workspace(&state, "1").front, Some(WindowId("1a2".into())));
        assert_eq!(workspace(&state, "3").front, Some(WindowId("1a6".into())));
        // the unmapped window, a hidden special workspace's, and none
        scene.workspace("1")["lastwindow"] = json!("0x5d0000aa");
        scene.workspace("2")["lastwindow"] = json!("0x5d0000a9");
        scene.workspace("3")["lastwindow"] = json!("0x0");
        let state = scene.state();
        for id in ["1", "2", "3"] {
            assert_eq!(workspace(&state, id).front, None, "{id}");
        }
    }

    #[test]
    fn geometry_is_relative_to_the_workspaces_area_below_the_reserved_edge() {
        let state = Scene::v057().state();
        let facts = |id: &str| {
            let window = window(&state, id);
            (window.x, window.y, window.width, window.height)
        };
        // DP-1's workspaces start at y 30, below the bar
        assert_eq!(facts("1a1"), (0, 0, 960, 1050));
        assert_eq!(facts("1a2"), (960, 0, 960, 525));
        assert_eq!(facts("1a4"), (400, 270, 600, 400));
        // eDP-1 sits at x 1920
        assert_eq!(facts("1a6"), (0, 0, 1440, 900));
        let first = workspace(&state, "1");
        assert_eq!((first.width, first.height), (1920, 1050));
        let third = workspace(&state, "3");
        assert_eq!((third.width, third.height), (1440, 900));
    }

    #[test]
    fn the_area_is_the_physical_size_over_the_scale_rotated_and_less_the_reserved_edges() {
        let area_of = |edit: &dyn Fn(&mut Value)| {
            let mut scene = Scene::v057();
            edit(scene.monitor("eDP-1"));
            let state = scene.state();
            let third = workspace(&state, "3");
            let window = window(&state, "1a6");
            (third.width, third.height, window.x, window.y)
        };
        assert_eq!(area_of(&|_| {}), (1440, 900, 0, 0));
        // 2880x1800 at 1.5 is 1920x1200
        assert_eq!(area_of(&|m| m["scale"] = json!(1.5)).0, 1920);
        assert_eq!(area_of(&|m| m["scale"] = json!(1.5)).1, 1200);
        // a fractional result rounds: 2560 / 1.5 = 1706.67
        let mut scene = Scene::v057();
        scene.monitor("eDP-1")["width"] = json!(2560);
        scene.monitor("eDP-1")["scale"] = json!(1.5);
        assert_eq!(workspace(&scene.state(), "3").width, 1707);
        // 90° and 270°, flipped or not, swap the sides
        for transform in [1, 3, 5, 7] {
            let (width, height, ..) = area_of(&|m| m["transform"] = json!(transform));
            assert_eq!((width, height), (900, 1440), "transform {transform}");
        }
        for transform in [0, 2, 4, 6] {
            let (width, height, ..) = area_of(&|m| m["transform"] = json!(transform));
            assert_eq!((width, height), (1440, 900), "transform {transform}");
        }
        // the reserved edges (left, top, right, bottom) move the origin and shrink the area
        let (width, height, x, y) = area_of(&|m| m["reserved"] = json!([10, 20, 30, 40]));
        assert_eq!((width, height), (1400, 840));
        assert_eq!((x, y), (-10, -20));
    }

    #[test]
    fn a_workspaces_origin_is_the_reserved_edge_and_a_windows_place_adds_to_it() {
        let state = Scene::v057().state();
        // DP-1 has a bar of 30 px, eDP-1 nothing
        let first = (workspace(&state, "1"), window(&state, "1a4"));
        assert_eq!((first.0.x, first.0.y), (0, 30));
        assert_eq!((first.0.x + first.1.x, first.0.y + first.1.y), (400, 300));
        let third = workspace(&state, "3");
        assert_eq!((third.x, third.y), (0, 0));
        let mut scene = Scene::v057();
        scene.monitor("eDP-1")["reserved"] = json!([10, 20, 30, 40]);
        let state = scene.state();
        let third = workspace(&state, "3");
        let window = window(&state, "1a6");
        assert_eq!((third.x, third.y), (10, 20));
        assert_eq!((third.x + window.x, third.y + window.y), (0, 0));
    }

    #[test]
    fn a_scale_of_zero_is_taken_as_one() {
        let mut scene = Scene::v057();
        scene.monitor("eDP-1")["scale"] = json!(0);
        assert_eq!(workspace(&scene.state(), "3").width, 2880);
    }

    #[test]
    fn a_disabled_monitor_has_no_area_and_shows_nothing() {
        let mut scene = Scene::v057();
        scene.monitor("eDP-1")["disabled"] = json!(true);
        let state = scene.state();
        assert!(!workspace(&state, "3").visible);
        assert_eq!(workspace(&state, "3").width, 0);
    }

    #[test]
    fn a_group_shares_the_id_of_its_first_window_and_others_have_their_own() {
        let state = Scene::v057().state();
        assert_eq!(window(&state, "1a2").group, "1a2");
        assert_eq!(window(&state, "1a3").group, "1a2");
        assert_eq!(window(&state, "1a1").group, "1a1");
        // a first member that isn't listed: the window's own id
        let mut scene = Scene::v057();
        scene.client("1a3")["grouped"] = json!(["0x5d0000ff", "0x5d0000a3"]);
        assert_eq!(window(&scene.state(), "1a3").group, "1a3");
    }

    #[test]
    fn a_background_tab_isnt_drawn() {
        let state = Scene::v057().state();
        assert!(window(&state, "1a2").visible);
        assert!(!window(&state, "1a3").visible);
    }

    #[test]
    fn only_windows_on_workspaces_a_monitor_shows_are_drawn() {
        let state = Scene::v057().state();
        for (id, visible) in [
            ("1a1", true),
            ("1a4", true),
            ("1a6", true),
            ("1a5", false),
            ("1a8", false),
        ] {
            assert_eq!(window(&state, id).visible, visible, "{id}");
        }
        let mut scene = Scene::v057();
        scene.monitor("DP-1")["activeWorkspace"] =
            json!({"address": "2", "id": 2, "type": "normal", "name": "2"});
        let state = scene.state();
        assert!(window(&state, "1a5").visible);
        assert!(!window(&state, "1a1").visible);
    }

    #[test]
    fn a_fullscreen_window_hides_the_others_on_its_workspace_only() {
        let state = Scene::v057().state();
        let mpv = window(&state, "1a6");
        assert!(mpv.fullscreen && mpv.visible);
        let covered = window(&state, "1a7");
        assert!(!covered.fullscreen && !covered.visible);
        // workspace 1 has no fullscreen window
        assert!(window(&state, "1a1").visible);
        assert!(window(&state, "1a4").visible);
    }

    #[test]
    fn maximised_is_not_fullscreen_and_hides_nothing() {
        let mut scene = Scene::v057();
        scene.client("1a6")["fullscreen"] = json!(1);
        let state = scene.state();
        assert!(!window(&state, "1a6").fullscreen);
        assert!(window(&state, "1a7").visible);
    }

    #[test]
    fn the_fullscreen_bit_counts_in_0_54s_flags_and_0_57s_counts_alike() {
        // 0.54 and 0.55 keep bit flags, so a window can be both maximised and fullscreen
        let mut scene = Scene::v055();
        scene.client("1a6")["fullscreen"] = json!(3);
        assert!(window(&scene.state(), "1a6").fullscreen);
        let mut scene = Scene::v057();
        scene.client("1a6")["fullscreen"] = json!(2);
        assert!(window(&scene.state(), "1a6").fullscreen);
        scene.client("1a6")["fullscreen"] = json!(0);
        assert!(!window(&scene.state(), "1a6").fullscreen);
        assert!(window(&scene.state(), "1a7").visible);
    }

    #[test]
    fn stacking_is_tiled_windows_by_position_then_floating_ones_by_focus() {
        let state = Scene::v057().state();
        let z = |id: &str| window(&state, id).z;
        assert_eq!((z("1a1"), z("1a2"), z("1a3")), (0, 1, 2));
        assert_eq!(z("1a4"), 3, "the floating window above the tiled ones");
        assert_eq!((z("1a6"), z("1a7")), (0, 1));
        // a second floating window that was focused more recently is above the first
        let mut scene = Scene::v057();
        let second = scene.client("1a1");
        second["floating"] = json!(true);
        second["focusHistoryID"] = json!(0);
        scene.client("1a2")["focusHistoryID"] = json!(1);
        let state = scene.state();
        assert!(window(&state, "1a1").z > window(&state, "1a4").z);
        // one that never had the focus is the lowest of the floating ones
        let mut scene = Scene::v057();
        scene.client("1a1")["floating"] = json!(true);
        scene.client("1a1")["focusHistoryID"] = json!(-1);
        let state = scene.state();
        assert!(window(&state, "1a1").z < window(&state, "1a4").z);
        assert!(window(&state, "1a1").z > window(&state, "1a3").z);
    }

    #[test]
    fn windows_that_never_had_the_focus_come_last() {
        let mut scene = Scene::v057();
        scene.client("1a2")["focusHistoryID"] = json!(-1);
        let state = scene.state();
        assert_eq!(state.windows.last().map(|w| w.id.0.as_str()), Some("1a2"));
        assert_eq!(state.windows[0].id.0, "1a1");
    }

    fn shown_special(mut scene: Scene) -> Scene {
        let special = if scene.monitors[0]["specialWorkspace"]
            .get("address")
            .is_some()
        {
            json!({"address": "special:scratch", "type": "special", "name": "special:scratch"})
        } else {
            json!({"id": -98, "name": "special:scratch"})
        };
        scene.monitor("DP-1")["specialWorkspace"] = special;
        scene
    }

    #[test]
    fn a_special_workspaces_windows_are_listed_only_while_a_monitor_shows_it() {
        for scene in [Scene::v055(), Scene::v057()] {
            assert!(
                !scene.state().windows.iter().any(|w| w.id.0 == "1a9"),
                "hidden"
            );
            let state = shown_special(scene).state();
            let scratch = window(&state, "1a9");
            // on the workspace the monitor shows, above its windows, at its place in the area
            assert_eq!(scratch.workspace, WorkspaceId("1".into()));
            assert_eq!(scratch.output, "DP-1");
            assert!(scratch.floating && scratch.visible);
            assert_eq!((scratch.x, scratch.y), (500, 170));
            assert_eq!(scratch.z, 4);
            assert_eq!(
                ids(&workspace(&state, "1").windows),
                ["1a1", "1a2", "1a3", "1a4", "1a9"]
            );
            assert_eq!(state.workspaces.len(), 4, "a special workspace isn't one");
        }
    }

    #[test]
    fn a_shown_special_workspace_without_windows_is_a_row() {
        for scene in [Scene::v055(), Scene::v057()] {
            let mut scene = shown_special(scene);
            scene.client("1a9")["mapped"] = json!(false);
            let rows = scene.project(&HashSet::new()).special;
            assert_eq!(rows.len(), 1);
            assert_eq!(
                (rows[0].id.as_str(), rows[0].output.as_str()),
                ("scratch", "DP-1")
            );
            assert_eq!(rows[0].windows.len(), 0);
        }
    }

    #[test]
    fn a_shown_special_workspace_is_drawn_over_a_fullscreen_window() {
        let mut scene = Scene::v057();
        // the scratch window on the workspace that has the fullscreen window
        scene.monitor("eDP-1")["specialWorkspace"] =
            json!({"address": "special:scratch", "type": "special", "name": "special:scratch"});
        scene.client("1a9")["monitor"] = json!(1);
        let state = scene.state();
        let scratch = window(&state, "1a9");
        assert_eq!(scratch.workspace, WorkspaceId("3".into()));
        assert!(scratch.visible);
        assert!(!window(&state, "1a7").visible);
    }

    #[test]
    fn a_window_on_a_workspace_that_a_special_one_covers_keeps_its_own_state() {
        let state = shown_special(Scene::v057()).state();
        assert!(window(&state, "1a1").visible);
        assert_eq!(window(&state, "1a1").z, 0);
    }

    #[test]
    fn urgent_windows_make_their_workspace_urgent() {
        let scene = Scene::v057();
        let snapshot = scene.project(&HashSet::from([Address(0x5d00_00a5)]));
        let state = &snapshot.state;
        assert!(window(state, "1a5").urgent);
        assert!(!window(state, "1a1").urgent);
        assert!(workspace(state, "2").urgent);
        assert!(!workspace(state, "1").urgent);
        // a window that is gone is no harm
        let snapshot = scene.project(&HashSet::from([Address(0x1234)]));
        assert!(snapshot.state.windows.iter().all(|window| !window.urgent));
    }

    #[test]
    fn the_snapshot_maps_ids_to_what_a_command_needs() {
        let snapshot = Scene::v057().project(&HashSet::new());
        assert_eq!(
            snapshot.windows.get(&WindowId("1a1".into())),
            Some(&Address(0x5d00_00a1))
        );
        assert_eq!(snapshot.windows.get(&WindowId("1a9".into())), None);
        assert_eq!(snapshot.windows.len(), 8);
        let mut workspaces: Vec<_> = snapshot
            .workspaces
            .iter()
            .map(|(id, selector)| (id.0.clone(), selector.clone()))
            .collect();
        workspaces.sort_by_key(|(id, _)| id.clone());
        assert_eq!(
            workspaces,
            [
                ("1".into(), Selector::Number(1)),
                ("2".into(), Selector::Number(2)),
                ("3".into(), Selector::Number(3)),
                ("name:web".into(), Selector::Name("web".into())),
            ]
        );
    }

    #[test]
    fn a_client_without_a_workspace_or_an_identifier_is_not_listed() {
        let mut scene = Scene::v057();
        scene.client("1a1")["workspace"] = json!({"address": "", "type": "", "name": ""});
        scene.client("1a5")["stableId"] = json!("");
        let state = scene.state();
        let listed: Vec<_> = state.windows.iter().map(|w| w.id.0.as_str()).collect();
        assert!(!listed.contains(&"1a1"));
        assert_eq!(listed.len(), 6, "{listed:?}");
    }

    #[test]
    fn replies_parse_through_the_json_entry_point() {
        let clients: Vec<Client> = reply::parse("j/clients", CLIENTS_57.as_bytes()).unwrap();
        assert_eq!(clients.len(), 10);
    }

    #[test]
    fn titles_and_classes_are_bounded_and_cleaned() {
        let mut scene = Scene::v057();
        scene.client("1a1")["title"] = json!(format!("a\u{202e}b\n{}", "t".repeat(100_000)));
        scene.client("1a1")["class"] = json!("k\u{202e}itty");
        let state = scene.state();
        let kitty = window(&state, "1a1");
        assert_eq!(kitty.title.chars().count(), MAX_NAME_CHARS);
        assert!(kitty.title.starts_with("ab t"));
        assert_eq!(kitty.app_id, "kitty");
    }
}
