//! `LayerWindow.blur-regions` and `blur-active` (`examples/features/blur`): a compositor that
//! implements `ext-background-effect-v1` blurs the panel, sway does not (docs/testing.md,
//! "Hyprland").

use atria_e2e::{Compositor, Session, Shell, expect, repo};

use super::{SHELL, problem_lines};

fn start() -> Shell {
    Shell::start(SHELL, repo("examples/features/blur"))
}

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_compositor_without_blur_leaves_the_panel_opaque_and_logs_nothing() {
    let session = Session::require();
    if session.compositor() != Compositor::Sway {
        eprintln!("e2e blur: skipped, the session runs another compositor");
        return;
    }
    let shell = start();
    let panel = shell.window("test-blur-panel");
    expect(panel.id("state")).to_have_text("opaque");
    assert_eq!(problem_lines(&shell), Vec::<String>::new());
}

#[test]
#[ignore = "end-to-end: runs in a headless Hyprland session (docs/testing.md)"]
fn a_compositor_with_blur_blurs_the_panel() {
    let session = Session::require();
    if session.compositor() != Compositor::Hyprland {
        eprintln!("e2e blur: skipped, the session runs another compositor");
        return;
    }
    let shell = start();
    let panel = shell.window("test-blur-panel");
    expect(panel.id("state")).to_have_text("blurred");
    assert_eq!(problem_lines(&shell), Vec::<String>::new());
}
