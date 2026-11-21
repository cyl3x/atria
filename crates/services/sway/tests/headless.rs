//! The sway service against the real sway of a headless session (docs/testing.md, "Headless
//! session"). Ignored by default; run it inside a session:
//!
//! ```text
//! headless -n NAME run cargo test -p atria-sway --test headless -- --ignored --nocapture
//! ```
//!
//! It refuses to run anywhere else: the socket comes from the session's own record of it, never
//! from `SWAYSOCK`, and its key presses come from the end-to-end kit's virtual keyboard, which
//! refuses to run outside a session too.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::time::Duration;

use atria_compositor::{Activate, ActivateWorkspace, Close, CompositorView};
use atria_core::actor::{Demand, DemandOf};
use atria_e2e::Session;
use atria_sway::{Run, Sway, SwayConfig, SwayState};
use atria_test_support::{Running, until};
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(10);
const WORKSPACE: &str = "atria-e2e";
const APP_ID: &str = "atria-sway-test";

/// What a window that shows the windows and workspaces reads.
fn reading() -> DemandOf<Sway> {
    Demand::default()
        .read(CompositorView::WINDOWS)
        .read(CompositorView::WORKSPACES)
}

fn summary(state: &SwayState) -> String {
    let mut lines = Vec::new();
    for output in &state.sway.outputs {
        lines.push(format!(
            "output {} active={} focused={} rect={:?}",
            output.id,
            output.active,
            output.focused,
            (output.x, output.y, output.width, output.height),
        ));
    }
    for workspace in &state.compositor.workspaces {
        lines.push(format!(
            "workspace {} on {} focused={} visible={}",
            workspace.name, workspace.output, workspace.focused, workspace.visible
        ));
    }
    for window in &state.compositor.windows {
        lines.push(format!(
            "window {} {} on {} focused={} floating={}",
            window.id.0, window.app_id, window.workspace.0, window.focused, window.floating
        ));
    }
    lines.join("\n")
}

async fn until_state(running: &mut Running<Sway>, check: impl Fn(&SwayState) -> bool) -> SwayState {
    let snapshot = until(&mut running.snapshot, |snapshot| check(&snapshot.value)).await;
    (*snapshot.value).clone()
}

fn on_workspace(state: &SwayState, name: &str) -> bool {
    state
        .compositor
        .workspaces
        .iter()
        .any(|workspace| workspace.name == name && workspace.focused)
}

/// sway takes the name whole: the quote and the semicolon start no command of their own.
async fn activate_a_workspace_named_with_quotes(running: &mut Running<Sway>) {
    let quoted = r#"e2e "q"; exec false, x"#;
    running.mailbox.act(ActivateWorkspace {
        workspace_id: quoted.into(),
    });
    until_state(running, |state| on_workspace(state, quoted)).await;
    running.mailbox.act(Run {
        command: "workspace back_and_forth".into(),
    });
    until_state(running, |state| {
        !state
            .compositor
            .workspaces
            .iter()
            .any(|workspace| workspace.name == quoted)
    })
    .await;
}

/// Activating the workspace that is focused stays on it, although sway is set to go back to the
/// previous workspace on that: the action asks for the workspace it names, not for a toggle.
async fn activate_the_focused_workspace_with_auto_back_and_forth(
    session: &Session,
    running: &mut Running<Sway>,
) {
    session.swaymsg(&["workspace_auto_back_and_forth", "yes"]);
    for name in ["e2e-previous", "e2e-current"] {
        running.mailbox.act(Run {
            command: format!("workspace {name}"),
        });
        until_state(running, |state| on_workspace(state, name)).await;
    }
    running.mailbox.act(ActivateWorkspace {
        workspace_id: "e2e-current".into(),
    });
    // actions run in order: once `e2e-done` is focused, the activation above has run. Going back
    // from it lands on the workspace it left: `e2e-current` if the activation stayed, else
    // `e2e-previous`.
    running.mailbox.act(Run {
        command: "workspace e2e-done".into(),
    });
    until_state(running, |state| on_workspace(state, "e2e-done")).await;
    running.mailbox.act(Run {
        command: "workspace back_and_forth".into(),
    });
    let state = until_state(running, |state| {
        on_workspace(state, "e2e-previous") || on_workspace(state, "e2e-current")
    })
    .await;
    assert!(
        on_workspace(&state, "e2e-current"),
        "the activation went back to the previous workspace"
    );
    running.mailbox.act(Run {
        command: "workspace back_and_forth".into(),
    });
    until_state(running, |state| on_workspace(state, "e2e-done")).await;
    session.swaymsg(&["workspace_auto_back_and_forth", "no"]);
}

/// Focusing a window by its identifier reaches sway's container, and the windows keep their
/// most-recently-used order.
async fn focus_by_identifier_and_the_order_of_use(session: &Session, running: &mut Running<Sway>) {
    let _first = session.open_window_as(APP_ID, "first");
    let _second = session.open_window_as(APP_ID, "second");
    let ours = |state: &SwayState| {
        state
            .compositor
            .windows
            .iter()
            .filter(|window| window.app_id == APP_ID)
            .count()
    };
    let state = until_state(running, |state| ours(state) == 2).await;
    let least_recent = state
        .compositor
        .windows
        .iter()
        .rev()
        .find(|window| window.app_id == APP_ID)
        .map(|window| window.id.clone())
        .expect("two windows of the test");
    running.mailbox.act(Activate {
        window_id: least_recent.0.clone(),
    });
    let state = until_state(running, |state| {
        state
            .compositor
            .windows
            .first()
            .is_some_and(|window| window.id == least_recent && window.focused)
    })
    .await;
    println!("focused {} by its identifier, now first", least_recent.0);
    let others: Vec<_> = state
        .compositor
        .windows
        .iter()
        .filter(|window| window.app_id == APP_ID && window.id != least_recent)
        .map(|window| window.id.clone())
        .collect();
    assert_eq!(others.len(), 1, "{}", summary(&state));

    // closing the focused window leaves the other first
    running.mailbox.act(Close {
        window_id: least_recent.0.clone(),
    });
    let state = until_state(running, |state| {
        !state
            .compositor
            .windows
            .iter()
            .any(|window| window.id == least_recent)
    })
    .await;
    let first = state.compositor.windows.first().map(|window| &window.id);
    let other = others.first();
    assert_eq!(first, other, "{}", summary(&state));
}

#[tokio::test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn real_sway_state_actions_and_bindings() {
    LocalSet::new()
        .run_until(async {
            let session = Session::require();
            let (sender, mut bindings) = mpsc::unbounded_channel();
            let config = SwayConfig::new(Some(session.sway_socket()), move |line| {
                sender.send(line.to_owned()).unwrap();
            });
            let mut running = Running::<Sway>::start(config);
            running.mailbox.demand(reading());
            timeout(PATIENCE, running.until_available())
                .await
                .unwrap_or_else(|_| panic!("not available: {:?}", running.availability.borrow()));

            let state = until_state(&mut running, |state| {
                !state.compositor.workspaces.is_empty()
            })
            .await;
            println!("state at start:\n{}", summary(&state));
            assert!(
                state
                    .sway
                    .outputs
                    .iter()
                    .any(|output| output.active && output.id.starts_with("HEADLESS-"))
            );
            assert_eq!(
                state
                    .compositor
                    .workspaces
                    .iter()
                    .filter(|workspace| workspace.focused)
                    .count(),
                1
            );
            assert!(state.compositor.windows.iter().all(|window| {
                state
                    .compositor
                    .workspaces
                    .iter()
                    .any(|workspace| workspace.id == window.workspace)
            }));

            // the binding is pressed only once sway has it: swaymsg returns after sway took it
            session.swaymsg(&["bindsym", "Mod4+F10", "nop atria call e2e"]);
            session.keyboard().chord("Super+F10");
            let binding = timeout(PATIENCE, bindings.recv())
                .await
                .expect("no binding arrived");
            assert_eq!(binding.as_deref(), Some("call e2e"));

            focus_by_identifier_and_the_order_of_use(&session, &mut running).await;
            activate_a_workspace_named_with_quotes(&mut running).await;
            activate_the_focused_workspace_with_auto_back_and_forth(&session, &mut running).await;

            running.mailbox.act(Run {
                command: format!("workspace {WORKSPACE}"),
            });
            until_state(&mut running, |state| on_workspace(state, WORKSPACE)).await;
            running.mailbox.act(Run {
                command: "workspace back_and_forth".into(),
            });
            let state = until_state(&mut running, |state| {
                !state
                    .compositor
                    .workspaces
                    .iter()
                    .any(|workspace| workspace.name == WORKSPACE)
            })
            .await;
            println!("state at the end:\n{}", summary(&state));

            running.shutdown().await;
        })
        .await;
}
