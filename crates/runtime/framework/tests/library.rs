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
    fn the_reported_index_follows_a_shrinking_count_and_the_row_comes_back() {
        let instance = cursor(10, 1, false);
        keys(&instance, &[PAGE_DOWN]);
        assert_eq!(count(&instance, "index"), 8);
        set(&instance, "count", Value::Number(3.0));
        slint::platform::update_timers_and_animations();
        assert_eq!(count(&instance, "index"), 2);
        set(&instance, "count", Value::Number(10.0));
        assert_eq!(count(&instance, "index"), 8, "a longer list restores it");
        set(&instance, "count", Value::Number(0.0));
        assert_eq!(count(&instance, "index"), 0);
        set(&instance, "count", Value::Number(10.0));
        assert_eq!(count(&instance, "index"), 8);
    }

    #[test]
    fn a_move_from_a_clamped_index_starts_at_the_reported_row() {
        let instance = cursor(10, 1, false);
        keys(&instance, &[PAGE_DOWN]);
        set(&instance, "count", Value::Number(3.0));
        keys(&instance, &[UP]);
        assert_eq!(count(&instance, "index"), 1);
        set(&instance, "count", Value::Number(10.0));
        assert_eq!(count(&instance, "index"), 1);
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
    fn a_wrapping_grid_wraps_in_reading_order() {
        // 0 1 2 3 / 4 5 6 7 / 8 9
        let instance = cursor(10, 4, true);
        keys(&instance, &[UP]);
        assert_eq!(count(&instance, "index"), 6, "-4 wraps to 6");
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 0, "10 wraps to 0");
        instance
            .invoke("point", &[Value::Number(9.0)])
            .expect("point");
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 3, "13 wraps to 3");
        keys(&instance, &[UP]);
        assert_eq!(count(&instance, "index"), 9);
        instance
            .invoke("point", &[Value::Number(7.0)])
            .expect("point");
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 1, "11 wraps to 1");
    }

    #[test]
    fn a_wrapping_grid_wraps_left_right_and_tab_across_the_ends() {
        let instance = cursor(10, 4, true);
        keys(&instance, &[LEFT]);
        assert_eq!(count(&instance, "index"), 9);
        keys(&instance, &[RIGHT]);
        assert_eq!(count(&instance, "index"), 0);
        keys(&instance, &[BACKTAB]);
        assert_eq!(count(&instance, "index"), 9);
        keys(&instance, &[TAB]);
        assert_eq!(count(&instance, "index"), 0);
    }

    #[test]
    fn a_wrapping_grid_with_fewer_items_than_columns_still_wraps() {
        let instance = cursor(3, 4, true);
        keys(&instance, &[DOWN]);
        assert_eq!(count(&instance, "index"), 1);
        keys(&instance, &[UP, UP]);
        assert_eq!(count(&instance, "index"), 2);
    }

    #[test]
    fn pages_stop_at_the_ends_with_wraps() {
        let instance = cursor(5, 1, true);
        keys(&instance, &[PAGE_UP]);
        assert_eq!(count(&instance, "index"), 0);
        keys(&instance, &[PAGE_DOWN, PAGE_DOWN]);
        assert_eq!(count(&instance, "index"), 4);
        assert_eq!(text(&instance, "moves"), "4,");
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
    fn the_close_delay_counts_from_the_panel_s_leave() {
        let instance = hover_group(0.0);
        call(&instance, "enter", "wifi");
        instance
            .set_property("held", Value::Bool(true))
            .expect("held");
        call(&instance, "leave", "wifi");
        pass(Duration::from_millis(200));
        instance
            .set_property("held", Value::Bool(false))
            .expect("held");
        pass(Duration::ZERO);
        // 50 ms past the close delay of the trigger's leave, 150 ms after the panel's
        pass(Duration::from_millis(150));
        assert_eq!(active(&instance), "wifi");
        pass(Duration::from_millis(100));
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

    const AREA_PICKER: &str = r#"
    import { AreaPicker } from "@atria/input.slint";
    import { Screen } from "@atria/window.slint";
    export { Screen }

    export component Test inherits Window {
        width: 200px;
        height: 200px;
        in-out property <length> handle-reach: 20px;
        out property <bool> has-area: picker.has-area;
        out property <length> area-x: picker.area-x;
        out property <length> area-y: picker.area-y;
        out property <length> area-width: picker.area-width;
        out property <length> area-height: picker.area-height;
        out property <int> picked;
        out property <int> released;
        out property <int> unhandled;
        public function set-area(x: length, y: length, width: length, height: length) {
            picker.set-area(x, y, width, height);
        }
        public function clear() { picker.clear(); }
        picker := AreaPicker {
            handle-reach: root.handle-reach;
            picked => { root.picked += 1; }
            released => { root.released += 1; }
        }
        FocusScope {
            init => { self.focus(); }
            key-pressed(event) => {
                let result = picker.press(event);
                if result == EventResult.reject { root.unhandled += 1; }
                result
            }
        }
    }
    "#;

    fn picker() -> ComponentInstance {
        let instance = instance(AREA_PICKER);
        set(&instance, "handle-reach", Value::Number(20.0));
        instance
            .set_global_property("Screen", "scale", Value::Number(1.0))
            .expect("Screen.scale");
        instance
    }

    fn at(x: f32, y: f32) -> LogicalPosition {
        LogicalPosition::new(x, y)
    }

    fn pointer_down(instance: &ComponentInstance, x: f32, y: f32) {
        let window = instance.window();
        window.dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: at(x, y),
            button: PointerEventButton::Left,
        });
    }

    fn pointer_to(instance: &ComponentInstance, x: f32, y: f32) {
        instance
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
    }

    fn pointer_up(instance: &ComponentInstance, x: f32, y: f32) {
        instance
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position: at(x, y),
                button: PointerEventButton::Left,
            });
    }

    fn drag(instance: &ComponentInstance, from: (f32, f32), to: (f32, f32)) {
        pointer_down(instance, from.0, from.1);
        pointer_to(instance, to.0, to.1);
        pointer_up(instance, to.0, to.1);
    }

    fn length(instance: &ComponentInstance, property: &str) -> f64 {
        match instance.get_property(property) {
            Ok(Value::Number(number)) => number,
            other => panic!("`{property}` is not a length: {other:?}"),
        }
    }

    fn area(instance: &ComponentInstance) -> [f64; 4] {
        ["area-x", "area-y", "area-width", "area-height"].map(|name| length(instance, name))
    }

    fn has_area(instance: &ComponentInstance) -> bool {
        matches!(instance.get_property("has-area"), Ok(Value::Bool(true)))
    }

    fn set_area(instance: &ComponentInstance, x: f64, y: f64, width: f64, height: f64) {
        instance
            .invoke("set-area", &[x, y, width, height].map(Value::Number))
            .expect("set-area");
    }

    #[test]
    fn a_drag_makes_an_area_and_reports_its_end() {
        let instance = picker();
        assert!(!has_area(&instance));
        pointer_down(&instance, 20.0, 30.0);
        pointer_to(&instance, 120.0, 90.0);
        assert_eq!(area(&instance), [20.0, 30.0, 100.0, 60.0]);
        assert_eq!(count(&instance, "released"), 0);
        pointer_up(&instance, 120.0, 90.0);
        assert!(has_area(&instance));
        assert_eq!(area(&instance), [20.0, 30.0, 100.0, 60.0]);
        assert_eq!(count(&instance, "released"), 1);
    }

    #[test]
    fn a_click_picks_nothing_and_keeps_an_area() {
        let instance = picker();
        drag(&instance, (40.0, 40.0), (40.0, 40.0));
        assert!(!has_area(&instance));
        assert_eq!(count(&instance, "released"), 0);

        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        drag(&instance, (10.0, 10.0), (10.0, 10.0));
        assert_eq!(area(&instance), [50.0, 50.0, 100.0, 100.0]);
        assert_eq!(count(&instance, "released"), 0);
    }

    #[test]
    fn a_drag_outside_an_area_replaces_it() {
        let instance = picker();
        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        drag(&instance, (5.0, 5.0), (25.0, 35.0));
        assert_eq!(area(&instance), [5.0, 5.0, 20.0, 30.0]);
    }

    #[test]
    fn each_handle_moves_its_edges() {
        // (handle point, edges that follow the pointer: left, top, right, bottom)
        let handles = [
            ((50.0, 50.0), (true, true, false, false)),
            ((100.0, 50.0), (false, true, false, false)),
            ((150.0, 50.0), (false, true, true, false)),
            ((150.0, 100.0), (false, false, true, false)),
            ((150.0, 150.0), (false, false, true, true)),
            ((100.0, 150.0), (false, false, false, true)),
            ((50.0, 150.0), (true, false, false, true)),
            ((50.0, 100.0), (true, false, false, false)),
        ];
        for ((x, y), (left, top, right, bottom)) in handles {
            let instance = picker();
            set_area(&instance, 50.0, 50.0, 100.0, 100.0);
            drag(&instance, (x, y), (x + 10.0, y + 7.0));
            let edge = |follows: bool, from: f64, by: f64| if follows { from + by } else { from };
            let (l, t) = (edge(left, 50.0, 10.0), edge(top, 50.0, 7.0));
            let (r, b) = (edge(right, 150.0, 10.0), edge(bottom, 150.0, 7.0));
            assert_eq!(
                area(&instance),
                [l, t, r - l, b - t],
                "the handle at ({x}, {y})"
            );
            assert_eq!(count(&instance, "released"), 1);
        }
    }

    #[test]
    fn a_corner_wins_over_a_side_where_they_overlap() {
        let instance = picker();
        set(&instance, "handle-reach", Value::Number(40.0));
        set_area(&instance, 50.0, 50.0, 64.0, 64.0);
        // 20 from the corner (50, 50) and 12 from the top side's handle (82, 50)
        drag(&instance, (70.0, 50.0), (70.0, 40.0));
        assert_eq!(area(&instance), [70.0, 40.0, 44.0, 74.0]);
    }

    #[test]
    fn a_side_takes_no_press_while_the_area_is_under_64_across_it() {
        let instance = picker();
        set_area(&instance, 50.0, 50.0, 63.0, 140.0);
        // on the top edge, mid-way: it moves the area, it doesn't stretch it
        drag(&instance, (81.0, 50.0), (81.0, 40.0));
        assert_eq!(area(&instance), [50.0, 40.0, 63.0, 140.0]);

        let instance = picker();
        set_area(&instance, 50.0, 50.0, 64.0, 140.0);
        drag(&instance, (82.0, 50.0), (82.0, 40.0));
        assert_eq!(area(&instance), [50.0, 40.0, 64.0, 150.0]);

        let instance = picker();
        set_area(&instance, 50.0, 50.0, 140.0, 63.0);
        drag(&instance, (50.0, 81.0), (40.0, 81.0));
        assert_eq!(area(&instance), [40.0, 50.0, 140.0, 63.0]);
    }

    #[test]
    fn a_drag_inside_moves_the_area() {
        let instance = picker();
        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        drag(&instance, (100.0, 100.0), (110.0, 95.0));
        assert_eq!(area(&instance), [60.0, 45.0, 100.0, 100.0]);
        assert_eq!(count(&instance, "released"), 1);
    }

    #[test]
    fn a_drag_past_the_opposite_edge_flips() {
        let instance = picker();
        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        drag(&instance, (150.0, 150.0), (20.0, 30.0));
        assert_eq!(area(&instance), [20.0, 30.0, 30.0, 20.0]);

        let instance = picker();
        drag(&instance, (100.0, 100.0), (60.0, 120.0));
        assert_eq!(area(&instance), [60.0, 100.0, 40.0, 20.0]);
    }

    #[test]
    fn motion_clamps_to_the_window() {
        let instance = picker();
        drag(&instance, (20.0, 20.0), (500.0, -40.0));
        assert_eq!(area(&instance), [20.0, 0.0, 180.0, 20.0]);

        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        drag(&instance, (100.0, 100.0), (700.0, -700.0));
        assert_eq!(area(&instance), [100.0, 0.0, 100.0, 100.0]);
    }

    #[test]
    fn a_cancel_keeps_the_previous_area() {
        let instance = picker();
        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        pointer_down(&instance, 150.0, 150.0);
        pointer_to(&instance, 180.0, 190.0);
        assert_eq!(area(&instance), [50.0, 50.0, 130.0, 140.0]);
        instance.window().dispatch_event(WindowEvent::PointerExited);
        assert_eq!(area(&instance), [50.0, 50.0, 100.0, 100.0]);
        assert_eq!(count(&instance, "released"), 0);

        let instance = picker();
        pointer_down(&instance, 20.0, 20.0);
        pointer_to(&instance, 80.0, 80.0);
        instance.window().dispatch_event(WindowEvent::PointerExited);
        assert!(!has_area(&instance));
    }

    #[test]
    fn edges_snap_to_device_pixels() {
        let instance = picker();
        instance
            .set_global_property("Screen", "scale", Value::Number(1.5))
            .expect("Screen.scale");
        drag(&instance, (10.2, 20.3), (100.1, 60.9));
        // 1.5 device pixels per logical pixel: edges at multiples of 2/3
        let [x, y, width, height] = area(&instance);
        for edge in [x, y, x + width, y + height] {
            let device = edge * 1.5;
            assert!(
                (device - device.round()).abs() < 1e-3,
                "{edge} is off the grid"
            );
        }
        assert!((x - 10.0).abs() < 0.4 && (x + width - 100.0).abs() < 0.4);
    }

    #[test]
    fn set_area_and_clear() {
        let instance = picker();
        set_area(&instance, 10.0, 20.0, 30.0, 40.0);
        assert!(has_area(&instance));
        assert_eq!(area(&instance), [10.0, 20.0, 30.0, 40.0]);
        set_area(&instance, -10.0, 190.0, 500.0, -5.0);
        assert_eq!(area(&instance), [0.0, 190.0, 200.0, 0.0]);
        instance.invoke("clear", &[]).expect("clear");
        assert!(!has_area(&instance));
        assert_eq!(area(&instance), [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(count(&instance, "released"), 0);
    }

    #[test]
    fn return_and_space_pick_only_with_an_area() {
        let instance = picker();
        key(&instance, RETURN);
        assert_eq!(count(&instance, "picked"), 0);
        assert_eq!(count(&instance, "unhandled"), 1);

        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        key(&instance, RETURN);
        key(&instance, " ");
        assert_eq!(count(&instance, "picked"), 2);
        repeat(&instance, RETURN);
        repeat(&instance, " ");
        assert_eq!(count(&instance, "picked"), 2);
        assert_eq!(count(&instance, "unhandled"), 3);
    }

    #[test]
    fn other_keys_are_not_the_pickers() {
        let instance = picker();
        set_area(&instance, 50.0, 50.0, 100.0, 100.0);
        keys(&instance, &["a", "\u{1b}", TAB, DOWN]);
        assert_eq!(count(&instance, "picked"), 0);
        assert_eq!(count(&instance, "unhandled"), 4);
    }

    const POINTER_SCROLL: &str = r#"
    import { Pointer, PointerScrollSource } from "@atria/window.slint";
    export { Pointer }

    export component Test inherits Window {
        width: 100px;
        height: 100px;
        in-out property <int> events;
        in-out property <float> last-delta: 1;
        in-out property <PointerScrollSource> source;
        in-out property <bool> stopped;
        TouchArea {
            scroll-event(e) => {
                root.events += 1;
                root.last-delta = e.delta-y / 1px;
                root.source = Pointer.scroll-source;
                root.stopped = Pointer.scroll-stopped;
                accept
            }
        }
    }
    "#;

    fn scroll(instance: &ComponentInstance, delta_y: f32) {
        instance
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(50.0, 50.0),
                delta_x: 0.0,
                delta_y,
            });
    }

    #[test]
    fn a_scroll_handler_reads_the_source_and_a_stop_of_no_distance_reaches_it() {
        let instance = instance(POINTER_SCROLL);
        let variant = |property| match instance.get_property(property) {
            Ok(Value::EnumerationValue(_, variant)) => variant,
            other => panic!("`{property}` is not an enum: {other:?}"),
        };
        let stopped = |property| matches!(instance.get_property(property), Ok(Value::Bool(true)));
        assert_eq!(
            match instance.get_global_property("Pointer", "scroll-source") {
                Ok(Value::EnumerationValue(_, variant)) => variant,
                other => panic!("{other:?}"),
            },
            "wheel",
            "a wheel until the runtime says otherwise"
        );

        instance
            .set_global_property(
                "Pointer",
                "scroll-source",
                Value::EnumerationValue("PointerScrollSource".into(), "finger".into()),
            )
            .unwrap();
        scroll(&instance, 12.0);
        assert_eq!(
            (count(&instance, "events"), variant("source")),
            (1, "finger".into())
        );
        assert!(!stopped("stopped"));

        instance
            .set_global_property("Pointer", "scroll-stopped", Value::Bool(true))
            .unwrap();
        scroll(&instance, 0.0);
        assert_eq!(count(&instance, "events"), 2, "no distance, still an event");
        assert_eq!(count(&instance, "last-delta"), 0);
        assert!(stopped("stopped"));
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
