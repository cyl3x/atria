//! The `Compositor` global as the protocols give it: the toplevel book and `ext-workspace`
//! projected onto [`CompositorState`]. No protocol says which workspace a window is on or where
//! it is, so those facts stay at the flags and defaults the shape has.

use atria_compositor::{
    CompositorState, CompositorView, Window, WindowId, Workspace, WorkspaceId, focused_output, view,
};
use atria_core::UnavailableReason;
use atria_core::definition::Project;

use crate::state::{Head, ProtocolsState, Toplevel};
use crate::view::needs_protocol;

/// What the global shows of `state`.
pub(crate) fn compositor_state(state: &ProtocolsState) -> CompositorState {
    let focused_window_output = state.toplevels.focused_output.as_deref();
    CompositorState {
        windows: state.toplevels.toplevels.iter().map(window).collect(),
        workspaces: state
            .workspaces
            .workspaces
            .iter()
            .filter(|workspace| !workspace.hidden)
            .map(|workspace| {
                let output = workspace.output.as_deref();
                let (width, height) = output
                    .and_then(|name| size_of(&state.outputs.heads, name))
                    .unwrap_or_default();
                Workspace {
                    id: WorkspaceId(workspace.id.0.clone()),
                    name: workspace.name.clone(),
                    number: workspace.number,
                    output: output.unwrap_or_default().to_owned(),
                    focused: workspace.active
                        && output.is_some()
                        && output == focused_window_output,
                    visible: workspace.active,
                    urgent: workspace.urgent,
                    front: None,
                    x: 0,
                    y: 0,
                    width,
                    height,
                    windows: Vec::new(),
                }
            })
            .collect(),
        keyboard_layouts: Vec::new(),
        keyboard_layout: None,
    }
}

fn window(toplevel: &Toplevel) -> Window {
    Window {
        id: WindowId(toplevel.id.0.clone()),
        app_id: toplevel.app_id.clone(),
        title: toplevel.title.clone(),
        workspace: WorkspaceId(String::new()),
        output: toplevel.output.clone().unwrap_or_default(),
        focused: toplevel.activated,
        urgent: false,
        floating: false,
        fullscreen: toplevel.fullscreen,
        minimized: toplevel.minimized,
        group: toplevel.id.0.clone(),
        x: 0,
        y: 0,
        width: 0,
        height: 0,
        visible: false,
        z: 0,
        own: false,
    }
}

/// The logical size of the output `name` where `Outputs` knows it.
fn size_of(heads: &[Head], name: &str) -> Option<(i32, i32)> {
    let head = heads
        .iter()
        .find(|head| head.enabled && head.id.0 == name)?;
    Some((
        i32::try_from(head.width).ok()?,
        i32::try_from(head.height).ok()?,
    ))
}

impl Project<ProtocolsState> for CompositorView {
    fn project(state: &ProtocolsState, (): &()) -> Self {
        view(&state.compositor)
    }

    fn focused_output(state: &ProtocolsState) -> Option<String> {
        focused_output(&state.compositor)
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        needs_protocol(state.toplevels.supported)
    }
}

impl AsRef<CompositorState> for ProtocolsState {
    fn as_ref(&self) -> &CompositorState {
        &self.compositor
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::state::{
        OutputId, OutputsState, ToplevelId, ToplevelsState, Workspace as ProtocolWorkspace,
        WorkspaceId as ProtocolWorkspaceId, WorkspacesState,
    };

    fn toplevel(id: &str, output: Option<&str>, activated: bool) -> Toplevel {
        Toplevel {
            id: ToplevelId(id.into()),
            app_id: format!("app-{id}"),
            title: format!("title {id}"),
            output: output.map(Into::into),
            activated,
            fullscreen: false,
            maximized: false,
            minimized: false,
            controllable: true,
        }
    }

    fn workspace(id: &str, output: Option<&str>, active: bool) -> ProtocolWorkspace {
        ProtocolWorkspace {
            id: ProtocolWorkspaceId(id.into()),
            name: format!("name {id}"),
            number: None,
            output: output.map(Into::into),
            active,
            urgent: false,
            hidden: false,
        }
    }

    fn head(name: &str, width: u32, height: u32, enabled: bool) -> Head {
        Head {
            id: OutputId(name.into()),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            enabled,
            modes: Vec::new(),
            current_mode: None,
            x: 0,
            y: 0,
            width,
            height,
            scale: 1.0,
            transform: crate::state::Transform::Normal,
            adaptive_sync: None,
        }
    }

    fn state(
        toplevels: Vec<Toplevel>,
        workspaces: Vec<ProtocolWorkspace>,
        heads: Vec<Head>,
    ) -> ProtocolsState {
        ProtocolsState {
            toplevels: Arc::new(ToplevelsState {
                supported: Some(true),
                identified: true,
                focused_output: toplevels
                    .iter()
                    .find(|toplevel| toplevel.activated)
                    .and_then(|toplevel| toplevel.output.clone()),
                toplevels,
            }),
            workspaces: Arc::new(WorkspacesState {
                supported: Some(true),
                workspaces,
            }),
            outputs: Arc::new(OutputsState {
                heads,
                ..OutputsState::default()
            }),
            ..ProtocolsState::default()
        }
    }

    #[test]
    fn a_window_has_what_the_book_says_and_the_defaults_of_what_no_protocol_says() {
        let mut fullscreen = toplevel("a", Some("DP-1"), true);
        fullscreen.fullscreen = true;
        let mut minimized = toplevel("b", None, false);
        minimized.minimized = true;
        // a window only `wlr` announces keeps the id the book gave it, and is not controllable
        let mut wlr_only = toplevel("wlr-3", Some("DP-1"), false);
        wlr_only.controllable = false;
        let shown = compositor_state(&state(
            vec![fullscreen, minimized, wlr_only],
            Vec::new(),
            Vec::new(),
        ));
        let ids: Vec<_> = shown
            .windows
            .iter()
            .map(|window| window.id.0.as_str())
            .collect();
        assert_eq!(
            ids,
            ["a", "b", "wlr-3"],
            "the book's order is the focus order"
        );
        let [a, b, _] = shown.windows.as_slice() else {
            panic!("three windows");
        };
        assert_eq!(
            (a.app_id.as_str(), a.title.as_str(), a.output.as_str()),
            ("app-a", "title a", "DP-1")
        );
        assert!(a.focused && a.fullscreen && !a.minimized);
        assert!(!b.focused && b.minimized && b.output.is_empty());
        for window in &shown.windows {
            assert_eq!(window.workspace, WorkspaceId(String::new()));
            assert_eq!(window.group, window.id.0);
            assert_eq!(
                (window.x, window.y, window.width, window.height, window.z),
                (0, 0, 0, 0, 0)
            );
            assert!(!window.visible && !window.floating && !window.urgent && !window.own);
        }
        let rows = view(&shown);
        assert!(rows.windows.iter().all(|row| row.workspace_index.is_none()));
    }

    #[test]
    fn a_workspace_has_its_output_its_size_and_its_number() {
        let mut one = workspace("1", Some("DP-1"), true);
        one.number = Some(3);
        one.urgent = true;
        let shown = compositor_state(&state(
            Vec::new(),
            vec![
                one,
                workspace("2", Some("DP-2"), false),
                workspace("3", None, false),
            ],
            vec![
                head("DP-1", 1920, 1080, true),
                head("DP-2", 800, 600, false),
            ],
        ));
        let [one, two, three] = shown.workspaces.as_slice() else {
            panic!("three workspaces");
        };
        assert_eq!(
            (one.name.as_str(), one.number, one.output.as_str()),
            ("name 1", Some(3), "DP-1")
        );
        assert_eq!((one.x, one.y, one.width, one.height), (0, 0, 1920, 1080));
        assert!(one.visible && one.urgent && !two.visible);
        // an output that is off or unknown has no size
        assert_eq!((two.width, two.height), (0, 0));
        assert_eq!(
            (three.output.as_str(), three.number, three.width),
            ("", None, 0)
        );
        assert!(
            shown
                .workspaces
                .iter()
                .all(|workspace| workspace.windows.is_empty() && workspace.front.is_none())
        );
    }

    #[test]
    fn a_hidden_workspace_is_left_out() {
        let mut hidden = workspace("h", Some("DP-1"), false);
        hidden.hidden = true;
        let shown = compositor_state(&state(
            Vec::new(),
            vec![workspace("1", None, true), hidden],
            Vec::new(),
        ));
        assert_eq!(shown.workspaces.len(), 1);
        assert_eq!(shown.workspaces[0].id.0, "1");
    }

    #[test]
    fn the_focused_workspace_is_the_active_one_on_the_output_of_the_focused_window() {
        let workspaces = || {
            vec![
                workspace("a1", Some("A"), true),
                workspace("a2", Some("A"), false),
                workspace("b1", Some("B"), true),
                workspace("none", None, true),
            ]
        };
        let focused = |shown: &CompositorState| -> Vec<String> {
            shown
                .workspaces
                .iter()
                .filter(|workspace| workspace.focused)
                .map(|workspace| workspace.id.0.clone())
                .collect()
        };
        let on_b = compositor_state(&state(
            vec![toplevel("w", Some("B"), true)],
            workspaces(),
            Vec::new(),
        ));
        assert_eq!(
            focused(&on_b),
            ["b1"],
            "one of two outputs' active workspaces"
        );
        assert_eq!(focused_output(&on_b).as_deref(), Some("B"));
        let on_a = compositor_state(&state(
            vec![toplevel("w", Some("A"), true)],
            workspaces(),
            Vec::new(),
        ));
        assert_eq!(focused(&on_a), ["a1"]);
        // no focused window, or one on no known output: nothing is focused
        for toplevels in [
            Vec::new(),
            vec![toplevel("w", Some("A"), false)],
            vec![toplevel("w", None, true)],
        ] {
            let shown = compositor_state(&state(toplevels, workspaces(), Vec::new()));
            assert_eq!(focused(&shown), Vec::<String>::new());
        }
    }

    #[test]
    fn there_are_no_keyboard_layouts_and_nothing_answers_for_a_workspaces_windows() {
        let shown = compositor_state(&state(
            vec![toplevel("a", None, true)],
            vec![workspace("1", None, true)],
            Vec::new(),
        ));
        assert_eq!(shown.keyboard_layouts, []);
        assert_eq!(view(&shown).keyboard_layout, None);
        assert_eq!(view(&shown).name, "", "the protocols name no compositor");
        let state = ProtocolsState {
            compositor: Arc::new(shown),
            ..ProtocolsState::default()
        };
        let of = atria_compositor::WindowsOf {
            workspace_id: "1".into(),
        };
        assert_eq!(
            atria_core::definition::FunctionOver::answer_over(&of, &state, &()),
            Vec::<atria_compositor::CompositorWindow>::new()
        );
    }

    #[test]
    fn a_change_of_the_outputs_alone_updates_the_area_of_a_workspace() {
        let mut state = state(
            Vec::new(),
            vec![workspace("1", Some("DP-1"), true)],
            vec![head("DP-1", 1920, 1080, true)],
        );
        state.compositor = Arc::new(compositor_state(&state));
        assert_eq!(state.compositor.workspaces[0].width, 1920);

        let updates = crate::client::Updates {
            outputs: Some(OutputsState {
                heads: vec![head("DP-1", 2560, 1440, true)],
                ..OutputsState::default()
            }),
            ..crate::client::Updates::default()
        };
        updates.into_state(&mut state);

        let area = &state.compositor.workspaces[0];
        assert_eq!((area.width, area.height), (2560, 1440));
    }

    #[test]
    fn the_global_is_available_while_a_window_protocol_is() {
        let with = |supported| {
            let mut state = state(Vec::new(), Vec::new(), Vec::new());
            Arc::make_mut(&mut state.toplevels).supported = supported;
            <CompositorView as Project<ProtocolsState>>::unavailable(&state)
        };
        assert_eq!(with(Some(true)), None);
        assert_eq!(with(Some(false)), Some(UnavailableReason::NotSupported));
        assert_eq!(with(None), Some(UnavailableReason::Starting));
    }
}
