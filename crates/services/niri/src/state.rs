//! The state niri's events build, and its projection to [`CompositorState`]. niri sends the whole
//! state when a stream starts and every change after it, so nothing is read again except the
//! outputs, which no event covers.

use std::collections::{HashMap, HashSet};

use atria_compositor::xkb::Registry;
use atria_compositor::{
    CompositorState, KeyboardLayout, Window, WindowId, Workspace, WorkspaceId, is_shell_process,
};
use atria_core::{MAX_NAME_CHARS, bounded_line};

use crate::reply::{
    Event, KeyboardLayoutsReply, LayoutReply, Timestamp, WindowReply, WorkspaceReply,
};

/// The prefix of a window's id: niri's own id, which isn't an `ext-foreign-toplevel-list`
/// identifier.
const WINDOW_PREFIX: &str = "niri:";

/// What an event changed, for the handler that applies a batch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Change {
    /// The state a projection reads.
    pub(crate) state: bool,
    /// The outputs, which are read again.
    pub(crate) outputs: bool,
}

impl Change {
    pub(crate) fn and(self, other: Self) -> Self {
        Self {
            state: self.state || other.state,
            outputs: self.outputs || other.outputs,
        }
    }

    const STATE: Self = Self {
        state: true,
        outputs: false,
    };
}

/// What niri has told so far.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct State {
    /// By output, then `idx`: niri doesn't send them in order.
    pub(crate) workspaces: Vec<WorkspaceReply>,
    pub(crate) windows: Vec<WindowReply>,
    /// The windows' ids, the most recently focused first.
    focus_order: Vec<u64>,
    focused: Option<u64>,
    layouts: KeyboardLayoutsReply,
    pub(crate) overview_open: bool,
    /// The logical size of each enabled output.
    pub(crate) outputs: HashMap<String, (u32, u32)>,
    /// The workspaces and the windows have both arrived: the stream's first state is complete.
    workspaces_seen: bool,
    windows_seen: bool,
}

impl State {
    /// Whether the stream's first state is complete.
    pub(crate) fn is_started(&self) -> bool {
        self.workspaces_seen && self.windows_seen
    }

    pub(crate) fn window(&self, id: u64) -> Option<&WindowReply> {
        self.windows.iter().find(|window| window.id == id)
    }

    pub(crate) fn has_workspace(&self, id: u64) -> bool {
        self.workspaces.iter().any(|workspace| workspace.id == id)
    }

    /// The index of the keyboard layout whose id is `id`, which `SwitchLayout` takes.
    pub(crate) fn layout_index(&self, registry: &Registry, id: &str) -> Option<usize> {
        self.layouts
            .names
            .iter()
            .position(|name| registry.from_description(name).id == id)
    }

    /// Applies an event, and says what it changed.
    pub(crate) fn apply(&mut self, event: Event) -> Change {
        match event {
            Event::WorkspacesChanged(workspaces) => {
                let mut workspaces = unique(workspaces, |workspace| workspace.id);
                workspaces.sort_by(|a, b| (&a.output, a.idx).cmp(&(&b.output, b.idx)));
                self.workspaces_seen = true;
                let change = if workspaces == self.workspaces {
                    Change::default()
                } else {
                    Change::STATE
                };
                self.workspaces = workspaces;
                // the outputs have no event of their own: a change of them is told by this one
                Change {
                    outputs: true,
                    ..change
                }
            }
            Event::WorkspaceUrgencyChanged { id, urgent } => {
                self.workspace(id, |workspace| workspace.is_urgent = urgent)
            }
            Event::WorkspaceActivated { id, focused } => self.activate(id, focused),
            Event::WorkspaceActiveWindowChanged { id, window } => {
                self.workspace(id, |workspace| workspace.active_window_id = window)
            }
            Event::WindowsChanged(windows) => {
                self.windows_seen = true;
                self.replace_windows(windows);
                Change::STATE
            }
            Event::WindowOpenedOrChanged(window) => self.upsert(*window),
            Event::WindowClosed(id) => {
                self.focus_order.retain(|known| *known != id);
                if self.focused == Some(id) {
                    self.focused = None;
                }
                let before = self.windows.len();
                self.windows.retain(|window| window.id != id);
                changed(self.windows.len() != before)
            }
            Event::WindowFocusChanged(id) => {
                let before = self.focused;
                self.focused = id;
                if let Some(id) = id.filter(|id| self.window(*id).is_some()) {
                    self.focus(id);
                }
                changed(before != id)
            }
            Event::WindowUrgencyChanged { id, urgent } => {
                self.window_mut(id, |window| window.is_urgent = urgent)
            }
            Event::WindowLayoutsChanged(layouts) => {
                layouts
                    .into_iter()
                    .fold(Change::default(), |change, (id, layout)| {
                        change.and(self.window_mut(id, |window| window.layout = layout))
                    })
            }
            Event::KeyboardLayoutsChanged(layouts) => {
                let change = changed(layouts != self.layouts);
                self.layouts = layouts;
                change
            }
            Event::KeyboardLayoutSwitched(idx) => {
                let change = changed(idx != self.layouts.current_idx);
                self.layouts.current_idx = idx;
                change
            }
            Event::OverviewOpenedOrClosed(open) => {
                let change = changed(open != self.overview_open);
                self.overview_open = open;
                change
            }
            Event::ConfigLoaded => Change {
                state: false,
                outputs: true,
            },
            Event::Ignored => Change::default(),
        }
    }

    fn workspace(&mut self, id: u64, edit: impl FnOnce(&mut WorkspaceReply)) -> Change {
        let Some(workspace) = self.workspaces.iter_mut().find(|known| known.id == id) else {
            return Change::default();
        };
        let before = workspace.clone();
        edit(workspace);
        changed(*workspace != before)
    }

    fn window_mut(&mut self, id: u64, edit: impl FnOnce(&mut WindowReply)) -> Change {
        let Some(window) = self.windows.iter_mut().find(|known| known.id == id) else {
            return Change::default();
        };
        let before = window.clone();
        edit(window);
        changed(*window != before)
    }

    /// A workspace is shown on its output; it also has the focus when `focused`.
    fn activate(&mut self, id: u64, focused: bool) -> Change {
        let Some(output) = self
            .workspaces
            .iter()
            .find(|workspace| workspace.id == id)
            .map(|workspace| workspace.output.clone())
        else {
            return Change::default();
        };
        let before = self.workspaces.clone();
        for workspace in &mut self.workspaces {
            if workspace.output == output {
                workspace.is_active = workspace.id == id;
            }
            if focused {
                workspace.is_focused = workspace.id == id;
            }
        }
        changed(before != self.workspaces)
    }

    /// The first state of the stream: the order is the focus timestamps', as far as there are
    /// some, and the focused window leads.
    fn replace_windows(&mut self, windows: Vec<WindowReply>) {
        let windows = unique(windows, |window| window.id);
        let mut order: Vec<&WindowReply> = windows.iter().collect();
        order.sort_by_key(|window| std::cmp::Reverse(window.focus_timestamp.map(Timestamp::key)));
        self.focus_order = order.iter().map(|window| window.id).collect();
        self.focused = windows
            .iter()
            .find(|window| window.is_focused)
            .map(|window| window.id);
        self.windows = windows;
        if let Some(id) = self.focused {
            self.focus(id);
        }
    }

    /// A window opened or changed. niri sends no `WindowFocusChanged` for the window that opens
    /// with the focus, so its own flag moves the focus; a focus event that came before the window
    /// did counts.
    fn upsert(&mut self, window: WindowReply) -> Change {
        let id = window.id;
        let focusing = window.is_focused && self.focused != Some(id);
        let is_new = self.window(id).is_none();
        let change = if let Some(known) = self.windows.iter_mut().find(|known| known.id == id) {
            let changed = *known != window;
            *known = window;
            changed
        } else {
            self.windows.push(window);
            self.focus_order.push(id);
            true
        };
        if focusing {
            self.focused = Some(id);
        }
        if focusing || (is_new && self.focused == Some(id)) {
            self.focus(id);
        }
        changed(change || focusing)
    }

    /// Moves a window to the front of the focus order.
    fn focus(&mut self, id: u64) {
        if self.focus_order.first() == Some(&id) {
            return;
        }
        self.focus_order.retain(|known| *known != id);
        self.focus_order.insert(0, id);
    }
}

/// The first of each id: an id twice would list a window or a workspace twice.
fn unique<T>(items: Vec<T>, id: impl Fn(&T) -> u64) -> Vec<T> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(id(item)))
        .collect()
}

fn changed(changed: bool) -> Change {
    if changed {
        Change::STATE
    } else {
        Change::default()
    }
}

pub(crate) fn window_id(id: u64) -> WindowId {
    WindowId(format!("{WINDOW_PREFIX}{id}"))
}

/// The niri id of a window id this crate made.
pub(crate) fn niri_window_id(id: &WindowId) -> Option<u64> {
    id.0.strip_prefix(WINDOW_PREFIX)?.parse().ok()
}

pub(crate) fn workspace_id(id: u64) -> WorkspaceId {
    WorkspaceId(id.to_string())
}

pub(crate) fn niri_workspace_id(id: &WorkspaceId) -> Option<u64> {
    id.0.parse().ok()
}

/// A length in logical pixels as niri's fractions give it.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a position or size in pixels is far below i32::MAX, and a cast saturates"
)]
fn pixels(value: f64) -> i32 {
    value.round() as i32
}

/// Where a window is, and whether that is known: floating windows have a position, tiled ones
/// only on niri releases after 26.04. Without one a window has its size, 0 and 0.
fn place(layout: &LayoutReply) -> (i32, i32, i32, i32, bool) {
    let (width, height) = layout.tile_size;
    match layout.tile_pos_in_workspace_view {
        Some((x, y)) => (pixels(x), pixels(y), pixels(width), pixels(height), true),
        None => (0, 0, pixels(width), pixels(height), false),
    }
}

/// The windows of each workspace, the most recently focused first, and each window's place in
/// the stacking order of its workspace: tiled windows, then floating ones, each by focus with the
/// latest on top.
fn stack<'a>(
    state: &'a State,
    listed: &[&'a WindowReply],
) -> (HashMap<u64, Vec<&'a WindowReply>>, HashMap<u64, i32>) {
    let mut members = HashMap::new();
    let mut levels = HashMap::new();
    for workspace in &state.workspaces {
        let on_it: Vec<&WindowReply> = listed
            .iter()
            .copied()
            .filter(|window| window.workspace_id == Some(workspace.id))
            .collect();
        let bottom_up = on_it
            .iter()
            .rev()
            .filter(|window| !window.is_floating)
            .chain(on_it.iter().rev().filter(|window| window.is_floating));
        for (level, window) in (0..).zip(bottom_up) {
            levels.insert(window.id, level);
        }
        members.insert(workspace.id, on_it);
    }
    (members, levels)
}

fn window_row(
    state: &State,
    window: &WindowReply,
    workspace: &WorkspaceReply,
    level: i32,
) -> Window {
    let (x, y, width, height, placed) = place(&window.layout);
    Window {
        id: window_id(window.id),
        app_id: bounded_line(window.app_id.clone().unwrap_or_default(), MAX_NAME_CHARS),
        title: bounded_line(window.title.clone().unwrap_or_default(), MAX_NAME_CHARS),
        workspace: workspace_id(workspace.id),
        output: workspace.output.clone().unwrap_or_default(),
        focused: state.focused == Some(window.id),
        urgent: window.is_urgent,
        floating: window.is_floating,
        fullscreen: false,
        minimized: false,
        group: window_id(window.id).0,
        x,
        y,
        width,
        height,
        visible: placed && workspace.is_active,
        z: level,
        own: is_shell_process(window.pid.filter(|pid| *pid > 0)),
    }
}

/// The number a name starts with: `2` for `2: web`, none for `web`.
fn leading_number(name: &str) -> Option<i32> {
    let digits = name.len() - name.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    name.get(..digits)?.parse().ok()
}

/// `on_it` are the workspace's windows, the most recently focused first.
fn workspace_row(state: &State, workspace: &WorkspaceReply, on_it: &[&WindowReply]) -> Workspace {
    // tiled windows by column and row, then floating ones by focus
    let mut tiled: Vec<&&WindowReply> = on_it.iter().filter(|window| !window.is_floating).collect();
    tiled.sort_by_key(|window| {
        window
            .layout
            .pos_in_scrolling_layout
            .unwrap_or((u64::MAX, 0))
    });
    let floating = on_it.iter().filter(|window| window.is_floating);
    let (width, height) = workspace
        .output
        .as_ref()
        .and_then(|output| state.outputs.get(output))
        .copied()
        .unwrap_or_default();
    let name = workspace.name.clone().map_or_else(
        || workspace.idx.to_string(),
        |name| bounded_line(name, MAX_NAME_CHARS),
    );
    Workspace {
        id: workspace_id(workspace.id),
        number: leading_number(&name),
        name,
        output: workspace.output.clone().unwrap_or_default(),
        focused: workspace.is_focused,
        visible: workspace.is_active,
        urgent: workspace.is_urgent
            || state
                .windows
                .iter()
                .any(|window| window.workspace_id == Some(workspace.id) && window.is_urgent),
        front: workspace
            .active_window_id
            .filter(|id| on_it.iter().any(|window| window.id == *id))
            .map(window_id),
        x: 0,
        y: 0,
        width: i32::try_from(width).unwrap_or(i32::MAX),
        height: i32::try_from(height).unwrap_or(i32::MAX),
        windows: tiled
            .into_iter()
            .chain(floating)
            .map(|window| window_id(window.id))
            .collect(),
    }
}

/// The state as `Compositor` shows it. Without `with_windows` no window is listed, and the
/// workspaces hold none and have no `front`: only what a window's urgency says of its workspace
/// stays.
pub(crate) fn project(state: &State, registry: &Registry, with_windows: bool) -> CompositorState {
    // the most recently focused first, and only the windows on a workspace niri lists
    let listed: Vec<&WindowReply> = state
        .focus_order
        .iter()
        .filter_map(|id| state.window(*id))
        .filter(|window| {
            with_windows
                && window
                    .workspace_id
                    .is_some_and(|id| state.has_workspace(id))
        })
        .collect();
    let (members, levels) = stack(state, &listed);

    let windows = listed
        .iter()
        .filter_map(|window| {
            let workspace = state
                .workspaces
                .iter()
                .find(|workspace| Some(workspace.id) == window.workspace_id)?;
            let level = levels.get(&window.id).copied().unwrap_or_default();
            Some(window_row(state, window, workspace, level))
        })
        .collect();
    let workspaces = state
        .workspaces
        .iter()
        .map(|workspace| {
            let on_it = members.get(&workspace.id).map_or(&[][..], Vec::as_slice);
            workspace_row(state, workspace, on_it)
        })
        .collect();

    let names = &state.layouts.names;
    CompositorState {
        windows,
        workspaces,
        keyboard_layouts: names
            .iter()
            .map(|name| registry.from_description(name))
            .collect::<Vec<KeyboardLayout>>(),
        keyboard_layout: Some(usize::from(state.layouts.current_idx))
            .filter(|idx| *idx < names.len()),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn window(id: u64, workspace: u64, floating: bool, focused: bool) -> WindowReply {
        WindowReply {
            id,
            workspace_id: Some(workspace),
            is_floating: floating,
            is_focused: focused,
            ..WindowReply::default()
        }
    }

    fn workspace(id: u64) -> WorkspaceReply {
        WorkspaceReply {
            id,
            idx: u8::try_from(id).unwrap_or_default(),
            output: Some("DP-1".into()),
            ..WorkspaceReply::default()
        }
    }

    /// An event over a few ids, so that sequences meet the same window and workspace again.
    fn event() -> impl Strategy<Value = Event> {
        let id = 1u64..5;
        prop_oneof![
            (id.clone(), 1u64..4, any::<bool>(), any::<bool>()).prop_map(
                |(id, workspace_id, floating, focused)| Event::WindowOpenedOrChanged(Box::new(
                    window(id, workspace_id, floating, focused)
                ))
            ),
            id.clone().prop_map(Event::WindowClosed),
            proptest::option::of(id.clone()).prop_map(Event::WindowFocusChanged),
            proptest::collection::vec(1u64..4, 0..4)
                .prop_map(|ids| Event::WorkspacesChanged(ids.into_iter().map(workspace).collect())),
            (1u64..4, any::<bool>())
                .prop_map(|(id, focused)| Event::WorkspaceActivated { id, focused }),
            (1u64..4, proptest::option::of(id.clone()))
                .prop_map(|(id, window)| { Event::WorkspaceActiveWindowChanged { id, window } }),
            proptest::collection::vec((id, 1u64..4), 0..4).prop_map(|windows| {
                Event::WindowsChanged(
                    windows
                        .into_iter()
                        .map(|(id, workspace_id)| window(id, workspace_id, false, false))
                        .collect(),
                )
            }),
        ]
    }

    #[test]
    fn the_number_is_what_the_name_starts_with_and_the_position_for_an_unnamed_workspace() {
        let number = |name: Option<&str>, idx: u8| {
            let mut state = State::default();
            state.apply(Event::WorkspacesChanged(vec![WorkspaceReply {
                id: 1,
                idx,
                name: name.map(str::to_owned),
                output: Some("DP-1".into()),
                ..WorkspaceReply::default()
            }]));
            project(&state, &Registry::default(), true).workspaces[0].number
        };
        assert_eq!(number(None, 3), Some(3));
        assert_eq!(number(Some("web"), 2), None);
        assert_eq!(number(Some("2: web"), 5), Some(2));
        assert_eq!(number(Some("007"), 5), Some(7));
        assert_eq!(number(Some("99999999999999"), 5), None);
    }

    #[test]
    fn without_a_reader_no_window_is_listed_and_urgency_stays() {
        let mut state = State::default();
        state.apply(Event::WorkspacesChanged(vec![workspace(1)]));
        let mut urgent = window(1, 1, false, true);
        urgent.is_urgent = true;
        state.apply(Event::WindowOpenedOrChanged(Box::new(urgent)));
        let unread = project(&state, &Registry::default(), false);
        assert_eq!(unread.windows.len(), 0);
        assert_eq!(unread.workspaces[0].windows.len(), 0);
        assert_eq!(unread.workspaces[0].front, None);
        assert!(unread.workspaces[0].urgent);
        let read = project(&state, &Registry::default(), true);
        assert_eq!(read.windows.len(), 1);
        assert_eq!(read.workspaces[0].windows.len(), 1);
    }

    #[test]
    fn a_focus_event_before_its_window_opens_still_puts_the_window_first_and_once() {
        let mut state = State::default();
        state.apply(Event::WorkspacesChanged(vec![workspace(1)]));
        state.apply(Event::WindowOpenedOrChanged(Box::new(window(
            1, 1, false, false,
        ))));
        state.apply(Event::WindowFocusChanged(Some(2)));
        state.apply(Event::WindowOpenedOrChanged(Box::new(window(
            2, 1, false, false,
        ))));
        let projected = project(&state, &Registry::default(), true);
        let ids: Vec<&str> = projected.windows.iter().map(|w| w.id.0.as_str()).collect();
        assert_eq!(ids, ["niri:2", "niri:1"]);
        assert!(projected.windows[0].focused);
    }

    proptest! {
        #[test]
        fn whatever_the_events_the_projection_is_consistent(
            events in proptest::collection::vec(event(), 0..40)
        ) {
            let mut state = State::default();
            for event in events {
                state.apply(event);
            }
            let projected = project(&state, &Registry::default(), true);
            let ids: HashSet<&WindowId> = projected.windows.iter().map(|w| &w.id).collect();
            prop_assert_eq!(ids.len(), projected.windows.len(), "a window twice");
            prop_assert!(projected.windows.iter().filter(|w| w.focused).count() <= 1);
            for workspace in &projected.workspaces {
                let members: Vec<&Window> = projected
                    .windows
                    .iter()
                    .filter(|w| w.workspace == workspace.id)
                    .collect();
                prop_assert_eq!(workspace.windows.len(), members.len());
                prop_assert!(workspace.windows.iter().all(|id| ids.contains(id)));
                let levels: HashSet<i32> = members.iter().map(|w| w.z).collect();
                prop_assert_eq!(levels.len(), members.len(), "levels are distinct");
                let floating_lowest = members.iter().filter(|w| w.floating).map(|w| w.z).min();
                let tiled_highest = members.iter().filter(|w| !w.floating).map(|w| w.z).max();
                if let Some((floating, tiled)) = floating_lowest.zip(tiled_highest) {
                    prop_assert!(floating > tiled, "floating windows are above");
                }
                prop_assert!(workspace.front.as_ref().is_none_or(|front| ids.contains(front)));
            }
        }
    }
}
