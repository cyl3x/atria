//! A field that takes the focus in a window created hidden keeps it at the first show.

use i_slint_core::platform::WindowEvent;
use i_slint_core::properties::ChangeTracker;
use slint::ComponentHandle as _;
use slint_interpreter::Value;

use atria_framework::ShellWindow as _;

fn source(forward: &str, asking: bool) -> String {
    format!(
        r#"
        import {{ LayerWindow, SecretField }} from "@atria/lib.slint";
        export global Probe {{ in-out property <string> typed; in-out property <bool> asking: {asking}; }}
        export component Shown inherits LayerWindow {{
            namespace: "dialog";
            starts-hidden: true;
            {forward}
            keys := FocusScope {{
                if Probe.asking: SecretField {{
                    autofocus: true;
                    clear-after: 0ms;
                    text <=> Probe.typed;
                }}
            }}
        }}
        "#
    )
}

/// What reaches the field when "a" is typed into a window created while `asking`.
fn typed(forward: &str, asking: bool) -> Value {
    let (window, _queue) = super::tests::named(&source(forward, asking), "Shown");
    let native = window.instance().window();
    window.set_shown(true);
    native.show().unwrap();
    native.dispatch_event(WindowEvent::WindowActiveChanged(true));
    ChangeTracker::run_change_handlers();
    window
        .instance()
        .set_global_property("Probe", "typed", Value::String("".into()))
        .unwrap();
    native.dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
    native.dispatch_event(WindowEvent::KeyReleased { text: "a".into() });
    window
        .instance()
        .get_global_property("Probe", "typed")
        .unwrap()
}

#[test]
fn a_field_with_autofocus_keeps_the_focus_in_a_window_created_while_it_is_asked() {
    assert_eq!(
        typed("", true),
        Value::String("a".into()),
        "no forward-focus"
    );
    assert_eq!(
        typed("forward-focus: keys;", true),
        Value::String("a".into()),
        "forward-focus to the scope around it"
    );
}
