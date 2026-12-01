//! The hand-written library files, compiled as a config imports them: they compile, and the input
//! elements behave as documented under Slint's testing backend.

#[cfg(test)]
mod library {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use i_slint_backend_testing::{init_no_event_loop, mock_elapsed_time};
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{ComponentHandle, LogicalPosition};
    use slint_interpreter::{Compiler, ComponentInstance, Value};

    /// Compiles `source` with `@atria` pointing at the library's directory, and makes an instance of
    /// its `Test` component.
    fn instance(source: &str) -> ComponentInstance {
        thread_local!(static PLATFORM: () = init_no_event_loop());
        PLATFORM.with(|()| ());
        let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui");
        let mut loader = Compiler::default();
        loader.set_library_paths(HashMap::from([("atria".to_owned(), ui)]));
        let compiled =
            spin_on::spin_on(loader.build_from_source(source.to_owned(), PathBuf::new()));
        let errors: Vec<_> = compiled.diagnostics().map(|d| d.to_string()).collect();
        assert!(
            !compiled.has_errors(),
            "the source doesn't compile: {errors:#?}"
        );
        let definition = compiled.component("Test").expect("a component `Test`");
        let instance = definition.create().expect("creating the component");
        instance.show().expect("showing the component");
        instance
    }

    #[expect(clippy::cast_possible_truncation, reason = "a few presses, counted")]
    fn count(instance: &ComponentInstance, property: &str) -> i32 {
        match instance.get_property(property) {
            Ok(Value::Number(number)) => number as i32,
            other => panic!("`{property}` is not a number: {other:?}"),
        }
    }

    fn press(instance: &ComponentInstance, button: PointerEventButton) {
        instance
            .window()
            .dispatch_event(WindowEvent::PointerPressed {
                position: LogicalPosition::new(50.0, 50.0),
                button,
            });
    }

    fn release(instance: &ComponentInstance, button: PointerEventButton) {
        instance
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position: LogicalPosition::new(50.0, 50.0),
                button,
            });
    }

    fn pass(time: Duration) {
        mock_elapsed_time(time);
    }

    const CLICK_AREA: &str = r#"
    import { ClickArea } from "@atria/input.slint";

    export component Test inherits Window {
        width: 100px;
        height: 100px;
        in-out property <int> held-left;
        in-out property <int> held-right;
        in-out property <int> held-middle;
        in-out property <int> released;
        in-out property <int> clicked;
        ClickArea {
            hold-delay: 400ms;
            hold-interval: 0ms;
            held(button) => {
                if button == PointerEventButton.left { root.held-left += 1; }
                if button == PointerEventButton.right { root.held-right += 1; }
                if button == PointerEventButton.middle { root.held-middle += 1; }
            }
            released-with(button) => { root.released += 1; }
            clicked-with(button) => { root.clicked += 1; }
        }
    }
    "#;

    #[test]
    fn a_long_press_holds_for_every_button() {
        for (button, property) in [
            (PointerEventButton::Left, "held-left"),
            (PointerEventButton::Right, "held-right"),
            (PointerEventButton::Middle, "held-middle"),
        ] {
            let instance = instance(CLICK_AREA);
            press(&instance, button);
            pass(Duration::from_millis(300));
            assert_eq!(count(&instance, property), 0, "{property} before the delay");
            pass(Duration::from_millis(200));
            assert_eq!(count(&instance, property), 1, "{property} after it");
            release(&instance, button);
            assert_eq!(count(&instance, "released"), 1);
        }
    }

    #[test]
    fn a_release_ends_the_hold() {
        let instance = instance(CLICK_AREA);
        press(&instance, PointerEventButton::Right);
        release(&instance, PointerEventButton::Right);
        pass(Duration::from_secs(2));
        assert_eq!(count(&instance, "held-right"), 0);
        assert_eq!(count(&instance, "clicked"), 1);
    }

    #[test]
    fn the_window_types_compile() {
        // the placement globals every window type fills, and the elements around them
        instance(
            r#"
    import { LayerWindow, LockWindow, Logic, NormalWindow, Shell, Surface, Appear, Armed, Keyboard, KeyNavigation, Ipc, Screen } from "@atria/window.slint";
    import { SliderArea, SecretField } from "@atria/input.slint";

    export component Bar inherits LayerWindow {
        in-out property <int> unused;
        reveal-edge: 4px;
        starts-hidden: true;
        SliderArea { }
        Appear { }
        Armed { }
    }
    export component Lock inherits LockWindow { SecretField { } }
    export component Settings inherits NormalWindow { }
    export component Watcher inherits Logic { }
    export component Test inherits Window { }
    "#,
        );
    }
}
