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

    const MARQUEE: &str = r#"
    import { Marquee, Surface } from "@atria/window.slint";
    export { Surface }

    export component Test inherits Window {
        width: 100px;
        height: 20px;
        in-out property <length> content: 300px;
        in-out property <bool> running: true;
        out property <length> moved: -box.absolute-position.x;
        Marquee {
            width: 100px;
            running: root.running;
            pause: 1s;
            speed: 50;
            box := Rectangle { width: root.content; height: 20px; }
        }
    }
    "#;

    fn marquee(content: f32) -> ComponentInstance {
        let instance = instance(MARQUEE);
        instance
            .set_property("content", Value::Number(content.into()))
            .expect("content");
        instance
            .set_global_property("Surface", "visible", Value::Bool(true))
            .expect("Surface.visible");
        instance
    }

    #[expect(clippy::cast_possible_truncation, reason = "a few hundred pixels")]
    fn moved(instance: &ComponentInstance) -> f32 {
        match instance.get_property("moved") {
            Ok(Value::Number(number)) => number as f32,
            other => panic!("`moved` is not a number: {other:?}"),
        }
    }

    fn assert_moved(instance: &ComponentInstance, expected: f32, when: &str) {
        let got = moved(instance);
        assert!((got - expected).abs() < 0.01, "{when}: {got} != {expected}");
    }

    /// Mock time fires a timer once per step however far it jumps, so time passes in 10 ms steps.
    fn advance(millis: u64) {
        for _ in 0..millis / 10 {
            pass(Duration::from_millis(10));
        }
    }

    #[test]
    fn content_that_fits_never_moves() {
        let instance = marquee(100.0);
        for _ in 0..200 {
            advance(100);
            assert_moved(&instance, 0.0, "fitting content");
        }
    }

    #[test]
    fn wide_content_rests_scrolls_rests_and_comes_back() {
        // each event lands within 10 ms after its nominal time
        let instance = marquee(300.0);
        advance(990);
        assert_moved(&instance, 0.0, "in the start rest");
        advance(10 + 10);
        assert_moved(&instance, 0.0, "the rest's one fire only starts the move");
        advance(60);
        assert_moved(&instance, 3.0, "one step, 50 px/s over 60 ms");
        advance(60 * 65);
        assert_moved(&instance, 198.0, "one step short of the end");
        advance(60);
        assert_moved(&instance, 200.0, "clamped at the end");
        advance(970);
        assert_moved(&instance, 200.0, "in the end rest");
        advance(30 + 60);
        assert_moved(&instance, 197.0, "moving back");
        advance(60 * 65);
        assert_moved(&instance, 2.0, "one step short of the start");
        advance(60);
        assert_moved(&instance, 0.0, "back at the start");
        advance(970);
        assert_moved(&instance, 0.0, "in the start rest again");
        advance(30 + 60);
        assert_moved(&instance, 3.0, "moving again");
    }

    #[test]
    fn a_content_change_returns_to_the_start() {
        let instance = marquee(300.0);
        advance(1100 + 60 * 10);
        assert!(moved(&instance) > 0.0);
        instance
            .set_property("content", Value::Number(400.0))
            .expect("content");
        advance(10);
        assert_moved(&instance, 0.0, "after the change");
        advance(960);
        assert_moved(&instance, 0.0, "resting again");
        advance(130);
        assert!(moved(&instance) > 0.0, "moving again");
    }

    #[test]
    fn not_running_returns_to_the_start_and_stays() {
        let instance = marquee(300.0);
        advance(1100 + 60 * 10);
        assert!(moved(&instance) > 0.0);
        instance
            .set_property("running", Value::Bool(false))
            .expect("running");
        advance(10);
        assert_moved(&instance, 0.0, "after running turned false");
        advance(5000);
        assert_moved(&instance, 0.0, "a while later");
    }

    #[test]
    fn hiding_returns_to_the_start() {
        let instance = marquee(300.0);
        advance(1100 + 60 * 10);
        assert!(moved(&instance) > 0.0);
        instance
            .set_global_property("Surface", "visible", Value::Bool(false))
            .expect("Surface.visible");
        advance(10);
        assert_moved(&instance, 0.0, "hidden");
        advance(5000);
        assert_moved(&instance, 0.0, "still hidden");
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
