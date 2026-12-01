//! Layer surfaces for checking the platform in the headless session (docs/testing.md): a bar along
//! the top of every output that reserves its height and follows outputs coming and going, and a
//! centred panel sized by its content, whose status line another thread lengthens through the
//! event-loop proxy, so the panel grows. The panel takes the keyboard and shows the last key and
//! whether Alt is held, and keeps the session from going idle until `i` is pressed; it has a text
//! field for shortcuts (click it, then Ctrl+A selects all), a button that counts clicks and a list
//! that shows how far it's scrolled, for driving with `headless input`. A 301×201 frame in the
//! top-left corner has its 1 px border complete on all four edges at a fractional scale only while
//! the buffer and the renderer agree on its size. Clicking the frame's left half moves it 20 px
//! further from its corner and between the top and overlay layers; its right half lets clicks
//! through. Clicking a bar switches it between reserving its height and 100 px. Both keep their
//! surface while they move (`WAYLAND_DEBUG=1` shows it). A bar's "popup" opens a 400×300 popup
//! below it, a surface of its own, with a nested popup beside its "nested" button; a click
//! outside closes them.
//!
//! ```sh
//! cargo build -p atria-wayland --example layers
//! headless spawn target/debug/examples/layers [--quit]
//! headless run swaymsg create_output                # a second bar appears
//! headless run swaymsg output HEADLESS-2 unplug     # and goes again
//! headless run swaymsg output HEADLESS-1 scale 1.5  # the frame keeps its border
//! ```
//!
//! `--quit` ends the event loop from the other thread after the update.

#![allow(
    missing_docs,
    reason = "an example binary; the items belong to its `slint!` window"
)]

use std::{
    cell::RefCell, collections::BTreeMap, error::Error, process::ExitCode, rc::Rc, time::Duration,
};

use atria_wayland::{
    Anchor, ExclusiveZone, Handle, KeyboardInteractivity, Layer, LayerConfig, Rect, WaylandPlatform,
};
use slint::ComponentHandle;

slint::slint! {
    #[edition = "1.19"]
    component PopupButton inherits Rectangle {
        in property <string> text;
        callback clicked;
        background: touch.has-hover ? #504945 : #3c3836;
        border-radius: 4px;
        HorizontalLayout {
            padding-left: 6px;
            padding-right: 6px;
            Text { text: root.text; color: #ebdbb2; font-size: 14px; vertical-alignment: center; }
        }
        touch := TouchArea { clicked => { root.clicked(); } }
    }

    export component Bar inherits Window {
        in property <string> output;
        callback clicked;
        background: #1d2021;
        TouchArea { clicked => { root.clicked(); } }
        HorizontalLayout {
            padding: 6px;
            spacing: 12px;
            Text { text: "atria"; color: #ebdbb2; font-size: 14px; }
            PopupButton {
                text: "popup";
                clicked => { panel.show(); }
                panel := PopupWindow {
                    y: parent.height + 6px;
                    width: 400px;
                    height: 300px;
                    close-policy: close-on-click-outside;
                    Rectangle {
                        background: #282828;
                        border-radius: 12px;
                        border-width: 1px;
                        border-color: #504945;
                        VerticalLayout {
                            padding: 16px;
                            spacing: 6px;
                            alignment: start;
                            Text { text: "400 × 300, below the bar"; color: #ebdbb2; font-size: 16px; }
                            HorizontalLayout {
                                alignment: start;
                                PopupButton {
                                    text: "nested";
                                    clicked => { nested.show(); }
                                    nested := PopupWindow {
                                        x: parent.width + 6px;
                                        width: 200px;
                                        height: 100px;
                                        Rectangle {
                                            background: #3c3836;
                                            border-radius: 8px;
                                            Text { text: "nested"; color: #b8bb26; }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Rectangle { horizontal-stretch: 1; }
            Text { text: "a bar on " + output; color: #a89984; font-size: 14px; }
        }
    }

    export component Frame inherits Window {
        callback clicked;
        width: 301px;
        height: 201px;
        background: #282828;
        Rectangle { border-width: 1px; border-color: #fb4934; }
        Text { text: "301 × 201"; color: #ebdbb2; }
        TouchArea { clicked => { root.clicked(); } }
    }

    export component Panel inherits Window {
        in property <string> status: "waiting for the other thread";
        property <string> last-key: "none";
        property <bool> alt-held;
        property <int> clicks;
        in property <bool> awake;
        callback toggle-awake;
        background: transparent;
        forward-focus: keys;

        function describe(text: string) -> string {
            if text == Key.Tab { return "Tab"; }
            if text == Key.Backtab { return "Backtab"; }
            if text == Key.Alt { return "Alt"; }
            if text == Key.Shift { return "Shift"; }
            if text == Key.Control { return "Control"; }
            if text == Key.Meta { return "Meta"; }
            if text == Key.Escape { return "Escape"; }
            if text == Key.Return { return "Return"; }
            return text;
        }

        keys := FocusScope {
            key-pressed(event) => {
                root.last-key = root.describe(event.text) + " pressed";
                root.alt-held = event.modifiers.alt;
                if event.text == "i" { root.toggle-awake(); }
                accept
            }
            key-released(event) => {
                root.last-key = root.describe(event.text) + " released";
                root.alt-held = event.modifiers.alt;
                accept
            }
            VerticalLayout {
                Rectangle {
                    background: #282828;
                    border-radius: 12px;
                    border-width: 1px;
                    border-color: #504945;
                    VerticalLayout {
                        padding: 16px;
                        spacing: 6px;
                        Text { text: "A panel sized by its content"; color: #ebdbb2; font-size: 16px; }
                        for row in 3: Text { text: "repeated row " + (row + 1); color: #a89984; }
                        Text { text: status; color: #b8bb26; }
                        Text { text: "key: " + last-key + (alt-held ? ", Alt held" : ""); color: #83a598; }
                        Text { text: (awake ? "keeps" : "lets") + " the session idle-free, i toggles"; color: #83a598; }
                        Rectangle {
                            height: 28px;
                            border-radius: 6px;
                            background: #1d2021;
                            TextInput {
                                x: 8px;
                                width: parent.width - 16px;
                                vertical-alignment: center;
                                color: #ebdbb2;
                                text: "a text field";
                            }
                        }
                        Rectangle {
                            height: 28px;
                            border-radius: 6px;
                            background: button.has-hover ? #504945 : #3c3836;
                            Text { text: "clicked " + clicks + " times"; color: #ebdbb2; }
                            button := TouchArea {
                                mouse-cursor: pointer;
                                clicked => { root.clicks += 1; }
                            }
                        }
                        list := Flickable {
                            height: 60px;
                            VerticalLayout {
                                for row in 10: Text { text: "scrollable row " + (row + 1); color: #a89984; }
                            }
                        }
                        Text { text: "scrolled to " + round(0 - list.content-y / 1px) + " px"; color: #83a598; }
                    }
                }
            }
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(error.as_ref());
            ExitCode::FAILURE
        }
    }
}

#[expect(clippy::print_stderr, reason = "an example without a log subscriber")]
fn report(error: &dyn Error) {
    eprintln!("layers: {error}");
    let mut source = error.source();
    while let Some(error) = source {
        eprintln!("  caused by: {error}");
        source = error.source();
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let quit = std::env::args().any(|arg| arg == "--quit");
    let platform = WaylandPlatform::new(atria_wayland::Renderer::Software)?;
    let handle = platform.handle();
    slint::platform::set_platform(Box::new(platform))?;

    let bars = Rc::new(RefCell::new(BTreeMap::new()));
    handle.on_outputs_changed({
        let handle = handle.clone();
        move || {
            if let Err(error) = follow_outputs(&handle, &mut bars.borrow_mut()) {
                report(error.as_ref());
            }
        }
    });

    let frame = Frame::new()?;
    let placement = LayerConfig {
        namespace: "example-frame".into(),
        anchor: Anchor {
            top: true,
            bottom: false,
            left: true,
            right: false,
        },
        ..LayerConfig::default()
    };
    handle.set_layer(frame.window(), placement.clone())?;
    let left_half = Rect {
        x: 0,
        y: 0,
        width: 150,
        height: 201,
    };
    handle.set_input_region(frame.window(), Some(vec![left_half]))?;
    frame.on_clicked(move_on_click(
        &handle,
        frame.as_weak(),
        placement,
        |placement| {
            placement.margins.top += 20;
            placement.margins.left += 20;
            placement.layer = match placement.layer {
                Layer::Top => Layer::Overlay,
                _ => Layer::Top,
            };
        },
    ));
    frame.show()?;

    let panel = Panel::new()?;
    handle.set_layer(
        panel.window(),
        LayerConfig {
            namespace: "example-panel".into(),
            layer: Layer::Overlay,
            keyboard: KeyboardInteractivity::Exclusive,
            ..LayerConfig::default()
        },
    )?;
    panel.on_toggle_awake({
        let handle = handle.clone();
        let weak = panel.as_weak();
        move || {
            let Some(panel) = weak.upgrade() else { return };
            let awake = !panel.get_awake();
            match handle.set_idle_inhibit(panel.window(), awake) {
                Ok(()) => panel.set_awake(awake),
                Err(error) => report(&error),
            }
        }
    });
    handle.set_idle_inhibit(panel.window(), true)?;
    panel.set_awake(true);
    panel.show()?;

    let weak = panel.as_weak();
    std::thread::spawn(move || {
        wait(Duration::from_millis(500));
        let updated = weak.upgrade_in_event_loop(|panel| {
            panel.set_status("updated from another thread, and wider than the panel was".into());
        });
        if updated.is_ok() && quit {
            wait(Duration::from_millis(500));
            if let Err(error) = slint::quit_event_loop() {
                report(&error);
            }
        }
    });

    slint::run_event_loop_until_quit()?;
    Ok(())
}

/// One bar per output: new outputs get one, bars of removed outputs go.
fn follow_outputs(handle: &Handle, bars: &mut BTreeMap<String, Bar>) -> Result<(), Box<dyn Error>> {
    let outputs = handle.outputs();
    bars.retain(|name, bar| {
        let present = outputs.iter().any(|output| &output.name == name);
        if !present && let Err(error) = bar.hide() {
            report(&error);
        }
        present
    });
    for output in outputs {
        if bars.contains_key(&output.name) {
            continue;
        }
        let bar = Bar::new()?;
        bar.set_output(output.name.as_str().into());
        let placement = LayerConfig {
            namespace: "example-bar".into(),
            anchor: Anchor {
                top: true,
                bottom: false,
                left: true,
                right: true,
            },
            exclusive_zone: ExclusiveZone::Auto,
            output: Some(output.name.clone()),
            ..LayerConfig::default()
        };
        handle.set_layer(bar.window(), placement.clone())?;
        bar.on_clicked(move_on_click(
            handle,
            bar.as_weak(),
            placement,
            |placement| {
                placement.exclusive_zone = match placement.exclusive_zone {
                    ExclusiveZone::Auto => ExclusiveZone::Reserve(100),
                    _ => ExclusiveZone::Auto,
                };
            },
        ));
        bar.show()?;
        bars.insert(output.name, bar);
    }
    Ok(())
}

/// A click handler that changes a window's placement with `step`, while it's shown.
fn move_on_click<C: ComponentHandle + 'static>(
    handle: &Handle,
    window: slint::Weak<C>,
    mut placement: LayerConfig,
    step: fn(&mut LayerConfig),
) -> impl FnMut() + 'static {
    let handle = handle.clone();
    move || {
        step(&mut placement);
        if let Some(window) = window.upgrade()
            && let Err(error) = handle.set_layer(window.window(), placement.clone())
        {
            report(&error);
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "the thread stands in for a service that would wait on an event"
)]
fn wait(duration: Duration) {
    std::thread::sleep(duration);
}
