//! The hand-written library files, compiled as a config imports them: they compile, and the input
//! elements behave as documented under Slint's testing backend.

#[cfg(test)]
mod library {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use i_slint_backend_testing::{init_no_event_loop, mock_elapsed_time};
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{ComponentHandle, LogicalPosition, SharedString};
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

    fn key(instance: &ComponentInstance, text: &str) {
        let text = SharedString::from(text);
        instance
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        instance
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn repeat(instance: &ComponentInstance, text: &str) {
        instance
            .window()
            .dispatch_event(WindowEvent::KeyPressRepeated {
                text: SharedString::from(text),
            });
    }

    fn set(instance: &ComponentInstance, property: &str, value: Value) {
        instance
            .set_property(property, value)
            .expect("setting a property");
    }

    fn text(instance: &ComponentInstance, property: &str) -> String {
        match instance.get_property(property) {
            Ok(Value::String(text)) => text.to_string(),
            other => panic!("`{property}` is not a string: {other:?}"),
        }
    }

    const LIST_CURSOR: &str = r#"
    import { ListCursor } from "@atria/input.slint";

    export component Test inherits Window {
        width: 100px;
        height: 100px;
        in-out property <int> count: 5;
        in-out property <int> columns: 1;
        in-out property <int> page: 8;
        in-out property <bool> wraps;
        out property <int> index: cursor.index;
        out property <string> moves;
        out property <string> activations;
        out property <int> unhandled;
        callback point(int);
        callback reset();
        point(i) => { cursor.point(i); }
        reset => { cursor.reset(); }
        cursor := ListCursor {
            count: root.count;
            columns: root.columns;
            page: root.page;
            wraps: root.wraps;
            moved(i) => { root.moves += i + ","; }
            activated(i) => { root.activations += i + ","; }
        }
        FocusScope {
            init => { self.focus(); }
            key-pressed(event) => {
                let result = cursor.press(event);
                if result == EventResult.reject { root.unhandled += 1; }
                result
            }
        }
    }
    "#;

    const UP: &str = "\u{F700}";
    const DOWN: &str = "\u{F701}";
    const LEFT: &str = "\u{F702}";
    const RIGHT: &str = "\u{F703}";
    const PAGE_UP: &str = "\u{F72C}";
    const PAGE_DOWN: &str = "\u{F72D}";
    const RETURN: &str = "\n";
    const TAB: &str = "\t";
    const BACKTAB: &str = "\u{19}";
    const SHIFT: &str = "\u{10}";

    fn cursor(count: i32, columns: i32, wraps: bool) -> ComponentInstance {
        let instance = instance(LIST_CURSOR);
        set(&instance, "count", Value::Number(count.into()));
        set(&instance, "columns", Value::Number(columns.into()));
        set(&instance, "wraps", Value::Bool(wraps));
        instance
    }

    fn keys(instance: &ComponentInstance, keys: &[&str]) {
        for pressed in keys {
            key(instance, pressed);
        }
    }

    #[test]
    fn an_empty_list_has_index_zero_and_nothing_moves_or_activates() {
        let instance = cursor(0, 1, true);
        keys(
            &instance,
            &[DOWN, UP, TAB, BACKTAB, PAGE_DOWN, PAGE_UP, RETURN],
        );
        assert_eq!(count(&instance, "index"), 0);
        assert_eq!(text(&instance, "moves"), "");
        assert_eq!(text(&instance, "activations"), "");
        assert_eq!(count(&instance, "unhandled"), 1, "only Return is rejected");
    }

    #[test]
    fn the_index_follows_a_shrinking_count_and_stays_there() {
        let instance = cursor(10, 1, false);
        keys(&instance, &[PAGE_DOWN]);
        assert_eq!(count(&instance, "index"), 8);
        set(&instance, "count", Value::Number(3.0));
        slint::platform::update_timers_and_animations();
        assert_eq!(count(&instance, "index"), 2);
        set(&instance, "count", Value::Number(10.0));
        assert_eq!(
            count(&instance, "index"),
            2,
            "a longer list doesn't bring it back"
        );
        set(&instance, "count", Value::Number(0.0));
        assert_eq!(count(&instance, "index"), 0);
    }

    #[test]
    fn a_list_stops_at_its_ends() {
        let instance = cursor(3, 1, false);
        keys(&instance, &[UP, DOWN, DOWN, DOWN, DOWN]);
        assert_eq!(count(&instance, "index"), 2);
        assert_eq!(text(&instance, "moves"), "1,2,");
    }

    #[test]
    fn a_list_wraps_at_its_ends_when_asked() {
        let instance = cursor(3, 1, true);
        keys(&instance, &[UP]);
        assert_eq!(count(&instance, "index"), 2);
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 0);
        keys(&instance, &[BACKTAB, TAB]);
        assert_eq!(text(&instance, "moves"), "2,0,2,0,");
    }

    #[test]
    fn tab_and_backtab_step_one() {
        let instance = cursor(5, 1, false);
        keys(&instance, &[TAB, TAB, BACKTAB]);
        assert_eq!(count(&instance, "index"), 1);
    }

    #[test]
    fn left_and_right_move_only_in_a_grid() {
        let list = cursor(5, 1, false);
        keys(&list, &[RIGHT, LEFT]);
        assert_eq!(count(&list, "index"), 0);
        assert_eq!(count(&list, "unhandled"), 2);
        let grid = cursor(5, 2, false);
        keys(&grid, &[RIGHT, RIGHT, LEFT]);
        assert_eq!(count(&grid, "index"), 1);
    }

    #[test]
    fn a_grid_moves_by_columns_and_lands_on_a_short_last_row() {
        // 0 1 2 3 / 4 5 6 7 / 8 9
        let instance = cursor(10, 4, false);
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 4);
        instance
            .invoke("point", &[Value::Number(7.0)])
            .expect("point");
        keys(&instance, &[DOWN]);
        assert_eq!(
            count(&instance, "index"),
            9,
            "column 3 has no row 2: the last item"
        );
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 9, "the last row stops");
        keys(&instance, &[UP, UP, UP]);
        assert_eq!(
            count(&instance, "index"),
            0,
            "the first row goes to the first item"
        );
        instance
            .invoke("point", &[Value::Number(8.0)])
            .expect("point");
        keys(&instance, &[DOWN]);
        assert_eq!(
            count(&instance, "index"),
            9,
            "the last row goes to the last item"
        );
    }

    #[test]
    fn a_wrapping_grid_keeps_its_column() {
        let instance = cursor(10, 4, true);
        keys(&instance, &[RIGHT, RIGHT]); // column 2, row 0
        keys(&instance, &[UP]);
        assert_eq!(count(&instance, "index"), 9, "column 2 of the last row");
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 1, "row 0, column 1");
    }

    #[test]
    fn pages_move_by_page_and_stop() {
        let instance = cursor(20, 1, true);
        set(&instance, "page", Value::Number(8.0));
        keys(&instance, &[PAGE_DOWN, PAGE_DOWN, PAGE_DOWN]);
        assert_eq!(count(&instance, "index"), 19);
        keys(&instance, &[PAGE_UP]);
        assert_eq!(count(&instance, "index"), 11);
        keys(&instance, &[PAGE_UP, PAGE_UP]);
        assert_eq!(count(&instance, "index"), 0);
    }

    #[test]
    fn return_activates_the_row_unless_repeated_or_modified() {
        let instance = cursor(3, 1, false);
        keys(&instance, &[DOWN, RETURN]);
        assert_eq!(text(&instance, "activations"), "1,");
        repeat(&instance, RETURN);
        assert_eq!(text(&instance, "activations"), "1,");
        assert_eq!(count(&instance, "unhandled"), 1);
        instance.window().dispatch_event(WindowEvent::KeyPressed {
            text: SharedString::from(SHIFT),
        });
        key(&instance, RETURN);
        assert_eq!(text(&instance, "activations"), "1,");
        assert_eq!(
            count(&instance, "unhandled"),
            3,
            "the Shift key and the Return"
        );
    }

    #[test]
    fn other_keys_are_rejected() {
        let instance = cursor(3, 1, false);
        keys(&instance, &["a", " "]);
        assert_eq!(count(&instance, "unhandled"), 2);
    }

    #[test]
    fn point_and_reset_move_and_report() {
        let instance = cursor(5, 1, false);
        instance
            .invoke("point", &[Value::Number(3.0)])
            .expect("point");
        assert_eq!(count(&instance, "index"), 3);
        instance
            .invoke("point", &[Value::Number(40.0)])
            .expect("point");
        assert_eq!(count(&instance, "index"), 4, "clamped");
        instance.invoke("reset", &[]).expect("reset");
        assert_eq!(count(&instance, "index"), 0);
        assert_eq!(text(&instance, "moves"), "3,4,0,");
    }

    const HOVER_GROUP: &str = r#"
    import { HoverGroup } from "@atria/input.slint";
    import { Surface } from "@atria/window.slint";
    export { Surface }

    export component Test inherits Window {
        width: 100px;
        height: 100px;
        in-out property <bool> held;
        in-out property <duration> open-delay;
        out property <string> active: group.active;
        public function enter(id: string) { group.enter(id); }
        public function leave(id: string) { group.leave(id); }
        public function close() { group.close(); }
        group := HoverGroup {
            open-delay: root.open-delay;
            close-delay: 300ms;
            held: root.held;
        }
    }
    "#;

    fn active(instance: &ComponentInstance) -> String {
        match instance.get_property("active") {
            Ok(Value::String(id)) => id.to_string(),
            other => panic!("`active` is not a string: {other:?}"),
        }
    }

    fn call(instance: &ComponentInstance, function: &str, id: &str) {
        instance
            .invoke(function, &[Value::String(id.into())])
            .expect("the function exists");
        // the timer and the `changed` handlers pick the new state up on the next update
        pass(Duration::ZERO);
    }

    fn hover_group(open_delay_ms: f64) -> ComponentInstance {
        let instance = instance(HOVER_GROUP);
        instance
            .set_global_property("Surface", "visible", Value::Bool(true))
            .expect("Surface.visible");
        instance
            .set_property("open-delay", Value::Number(open_delay_ms))
            .expect("open-delay");
        instance
    }

    #[test]
    fn a_hover_group_opens_at_once_without_a_delay() {
        let instance = hover_group(0.0);
        call(&instance, "enter", "wifi");
        assert_eq!(active(&instance), "wifi");
    }

    #[test]
    fn a_hover_group_opens_after_the_open_delay() {
        let instance = hover_group(200.0);
        call(&instance, "enter", "wifi");
        assert_eq!(active(&instance), "");
        pass(Duration::from_millis(150));
        assert_eq!(active(&instance), "");
        pass(Duration::from_millis(100));
        assert_eq!(active(&instance), "wifi");
    }

    #[test]
    fn leaving_cancels_a_pending_open() {
        let instance = hover_group(200.0);
        call(&instance, "enter", "wifi");
        pass(Duration::from_millis(100));
        call(&instance, "leave", "wifi");
        pass(Duration::from_secs(1));
        assert_eq!(active(&instance), "");
    }

    #[test]
    fn an_open_group_switches_at_once_and_closes_after_the_close_delay() {
        let instance = hover_group(200.0);
        call(&instance, "enter", "wifi");
        pass(Duration::from_millis(250));
        // the new trigger's enter comes before the old one's leave
        call(&instance, "enter", "volume");
        call(&instance, "leave", "wifi");
        assert_eq!(active(&instance), "volume");
        pass(Duration::from_secs(1));
        assert_eq!(active(&instance), "volume");
        call(&instance, "leave", "volume");
        pass(Duration::from_millis(250));
        assert_eq!(active(&instance), "volume");
        pass(Duration::from_millis(100));
        assert_eq!(active(&instance), "");
    }

    #[test]
    fn entering_the_panel_before_the_close_delay_keeps_it_open() {
        let instance = hover_group(0.0);
        call(&instance, "enter", "wifi");
        // the panel's hover starts before the trigger's ends
        instance
            .set_property("held", Value::Bool(true))
            .expect("held");
        call(&instance, "leave", "wifi");
        pass(Duration::from_secs(2));
        assert_eq!(active(&instance), "wifi");
        instance
            .set_property("held", Value::Bool(false))
            .expect("held");
        pass(Duration::ZERO);
        pass(Duration::from_millis(250));
        assert_eq!(active(&instance), "wifi");
        pass(Duration::from_millis(100));
        assert_eq!(active(&instance), "");
    }

    #[test]
    fn entering_again_cancels_the_close() {
        let instance = hover_group(0.0);
        call(&instance, "enter", "wifi");
        call(&instance, "leave", "wifi");
        pass(Duration::from_millis(200));
        call(&instance, "enter", "wifi");
        pass(Duration::from_secs(1));
        assert_eq!(active(&instance), "wifi");
    }

    #[test]
    fn close_and_hiding_the_window_clear_the_active_id() {
        let instance = hover_group(0.0);
        call(&instance, "enter", "wifi");
        instance.invoke("close", &[]).expect("close");
        assert_eq!(active(&instance), "");
        call(&instance, "enter", "wifi");
        assert_eq!(active(&instance), "wifi");
        instance
            .set_global_property("Surface", "visible", Value::Bool(false))
            .expect("Surface.visible");
        pass(Duration::ZERO);
        assert_eq!(active(&instance), "");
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
