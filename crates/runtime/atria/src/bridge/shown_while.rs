//! `shown-while`: a window that starts hidden asks to be shown and hidden at its condition's
//! edges, and the requests a window's `init` makes reach the runtime.

use std::time::Duration;

use atria_framework::ShellWindow as _;
use atria_wayland::Output;
use i_slint_core::properties::ChangeTracker;
use slint_interpreter::Value;
use tokio::sync::mpsc::UnboundedReceiver;

use super::Window;
use super::tests::named;
use crate::commands::{Command, Commands};

const SOURCE: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    export global Flag { in-out property <bool> on; in-out property <int> other; }
    export component Shown inherits LayerWindow {
        namespace: "dialog";
        starts-hidden: true;
        linger: 150ms;
        shown-while: Flag.on;
    }
"#;

/// The window of `source`'s `Shown`, following its condition, with the commands it queues.
fn following(source: &str) -> (Window, UnboundedReceiver<Command>) {
    let (mut window, _queue) = named(source, "Shown");
    let (commands, queue) = Commands::new();
    window.follow_shown_while(&commands);
    (window, queue)
}

fn set(window: &Window, property: &str, value: Value) {
    window
        .instance()
        .set_global_property("Flag", property, value)
        .unwrap();
    ChangeTracker::run_change_handlers();
}

fn sent(queue: &mut UnboundedReceiver<Command>) -> Vec<String> {
    std::iter::from_fn(|| queue.try_recv().ok())
        .map(|command| format!("{command:?}"))
        .collect()
}

#[test]
fn a_library_callback_called_from_init_reaches_the_runtime() {
    let (_window, mut queue) = named(
        r#"
        import { LayerWindow, Shell } from "@atria/lib.slint";
        export component Opens inherits LayerWindow {
            namespace: "opens";
            init => { Shell.show("other"); }
        }
        "#,
        "Opens",
    );
    assert_eq!(sent(&mut queue), [r#"Show("other", None)"#]);
}

#[test]
fn show_on_and_the_windows_own_requests_carry_their_output() {
    let (window, mut queue) = named(
        r#"
        import { LayerWindow, Shell } from "@atria/lib.slint";
        export component Opens inherits LayerWindow {
            namespace: "opens";
            per-output: true;
            output: "DP-1";
            init => {
                Shell.show-on("other", "DP-2");
                Shell.toggle-on("other", "DP-3");
            }
        }
        "#,
        "Opens",
    );
    assert_eq!(window.placement().layer.output.as_deref(), Some("DP-1"));
    assert_eq!(
        sent(&mut queue),
        [
            r#"Show("other", Some("DP-2"))"#,
            r#"Toggle("other", Some("DP-3"))"#
        ]
    );
    for callback in ["hide", "toggle"] {
        window
            .instance()
            .invoke_global("Surface", callback, &[])
            .unwrap();
    }
    assert_eq!(
        sent(&mut queue),
        [r#"Hide("opens", None)"#, r#"Toggle("opens", None)"#],
        "the window's own output isn't known until the runtime says"
    );
    window.set_output(&Output {
        name: "DP-1".into(),
        scale: 1.0,
        x: 0,
        y: 0,
        width: 1280,
        height: 720,
    });
    window
        .instance()
        .invoke_global("Surface", "show", &[])
        .unwrap();
    assert_eq!(sent(&mut queue), [r#"Show("opens", Some("DP-1"))"#]);
}

#[test]
fn a_condition_that_holds_at_creation_starts_the_window_shown() {
    let (window, mut queue) =
        following(&SOURCE.replace("property <bool> on;", "property <bool> on: true;"));
    assert_eq!(window.shown_while(), Some(true));
    assert_eq!(sent(&mut queue), Vec::<String>::new(), "no edge to follow");
    let (window, _) = following(SOURCE);
    assert_eq!(window.shown_while(), Some(false));
}

const KINDS: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    export global Flag { in-out property <bool> on; }
    component Base inherits LayerWindow {
        starts-hidden: true;
        shown-while: Flag.on;
    }
    export component Inherits inherits Base { namespace: "inherits"; }
    export component TwoWay inherits LayerWindow {
        namespace: "two-way";
        starts-hidden: true;
        shown-while <=> Flag.on;
    }
    export component Unbound inherits LayerWindow {
        namespace: "unbound";
        starts-hidden: true;
    }
    export component Shown inherits LayerWindow { namespace: "shown"; }
"#;

#[test]
fn a_two_way_or_inherited_binding_follows_its_condition() {
    for (name, namespace) in [("TwoWay", "two-way"), ("Inherits", "inherits")] {
        let (window, mut queue) = named(KINDS, name);
        assert_eq!(window.shown_while(), Some(false), "{name}");
        set(&window, "on", Value::Bool(true));
        assert_eq!(
            sent(&mut queue),
            [format!(r#"Follow("{namespace}", None)"#)],
            "{name}"
        );
    }
}

#[test]
fn a_hidden_window_that_binds_nothing_never_asks_to_show() {
    let (window, mut queue) = named(KINDS, "Unbound");
    set(&window, "on", Value::Bool(true));
    assert_eq!(sent(&mut queue), Vec::<String>::new());
    assert_eq!(window.shown_while(), Some(false));
}

#[test]
fn a_window_that_starts_shown_follows_nothing() {
    let (window, _) = named(KINDS, "Shown");
    assert_eq!(window.shown_while(), None);
}

#[test]
fn the_window_is_shown_when_it_turns_true_and_hidden_with_its_linger_when_it_turns_false() {
    let (window, mut queue) = following(SOURCE);
    set(&window, "on", Value::Bool(true));
    assert_eq!(sent(&mut queue), [r#"Follow("dialog", None)"#]);
    set(&window, "on", Value::Bool(false));
    assert_eq!(sent(&mut queue), [r#"Follow("dialog", None)"#]);
    assert_eq!(
        window.placement().linger,
        Duration::from_millis(150),
        "the hide is the one Shell.hide makes, which lingers"
    );
}

#[test]
fn only_the_edges_count_so_a_hide_in_between_stands() {
    let (window, mut queue) = following(SOURCE);
    set(&window, "on", Value::Bool(true));
    set(&window, "other", Value::Number(1.0));
    set(&window, "on", Value::Bool(true));
    assert_eq!(
        sent(&mut queue),
        [r#"Follow("dialog", None)"#],
        "nothing asks again while the condition holds, so a Shell.hide stays"
    );
    set(&window, "on", Value::Bool(false));
    set(&window, "on", Value::Bool(true));
    assert_eq!(
        sent(&mut queue),
        [r#"Follow("dialog", None)"#, r#"Follow("dialog", None)"#],
        "the next false-to-true shows it again"
    );
}
