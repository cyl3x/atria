//! Toplevel windows for checking the platform in the headless session (docs/testing.md): a
//! floating dialog, 320×140 with a text field and a `ComboBox` whose popup reaches out of the
//! window, and a tiled window that takes the size the compositor gives it. The dialog asks for a
//! fixed size, so sway and Hyprland float and centre it; the tiled one doesn't, and tiles. Both
//! report on stderr what the platform did: each distinct size and scale a window rendered at (the
//! first line is the first frame's), a close request from the compositor (`swaymsg kill` or the
//! frame's close button; the dialog closes, the tiled window stays), what the dialog's field and
//! `ComboBox` got, and with `--lock` the session lock's course.
//!
//! ```sh
//! cargo build -p atria-wayland --example toplevel
//! headless spawn target/debug/examples/toplevel
//! headless run swaymsg -t get_tree        # app ids and titles, the dialog floating, the other tiled
//! headless run swaymsg '[app_id=example-dialog] kill'
//! headless shot out.png
//! ```
//!
//! `--server-decorations` asks for the compositor's title bar and border (sway gives it to a
//! floating window that asks), `--inhibit` keeps the session from going idle while the dialog is
//! shown, and `--lock` locks the session with a red lock window per output and shows the dialog
//! only once it is locked: the dialog takes no keys until Escape, typed into the lock window,
//! unlocks. An example for the headless session only: it takes the session lock.

#![allow(
    missing_docs,
    reason = "an example binary; the items belong to its `slint!` window"
)]

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    error::Error,
    ops::ControlFlow,
    rc::Rc,
};

use atria_wayland::{Decorations, Handle, LockState, ToplevelConfig, WaylandPlatform};
use slint::{CloseRequestResponse, ComponentHandle, RenderingState};

slint::slint! {
    #[edition = "1.19"]
    import { ComboBox } from "std-widgets.slint";

    export component Dialog inherits Window {
        title: "Floating dialog";
        preferred-width: 320px;
        preferred-height: 140px;
        background: #282828;
        forward-focus: field;
        callback typed(string);
        callback picked(string);
        Rectangle { border-width: 1px; border-color: #fb4934; }
        VerticalLayout {
            padding: 16px;
            spacing: 8px;
            Text { text: "A floating dialog"; color: #ebdbb2; font-size: 16px; }
            Rectangle {
                height: 28px;
                background: #1d2021;
                border-radius: 4px;
                field := TextInput {
                    x: 8px;
                    width: parent.width - 16px;
                    vertical-alignment: center;
                    color: #ebdbb2;
                    edited => { root.typed(self.text); }
                }
            }
            ComboBox {
                model: ["one", "two", "three"];
                selected(value) => { root.picked(value); }
            }
        }
    }

    export component Tiled inherits Window {
        title: "Tiled window";
        preferred-width: 480px;
        preferred-height: 300px;
        min-width: 200px;
        min-height: 120px;
        background: #3c3836;
        Rectangle { border-width: 1px; border-color: #b8bb26; }
        Text {
            x: 12px;
            y: 12px;
            text: "A window the compositor tiles and resizes: " + round(root.width / 1px) + " × " + round(root.height / 1px);
            color: #ebdbb2;
        }
    }

    export component Lock inherits Window {
        in property <string> output;
        callback key(string);
        background: #cc241d;
        forward-focus: keys;
        keys := FocusScope {
            key-pressed(event) => { root.key(event.text); accept }
            Text {
                text: "locked on " + root.output;
                color: #fbf1c7;
                horizontal-alignment: center;
                vertical-alignment: center;
            }
        }
    }
}

// the end-to-end test includes this file as a module and calls `run` itself
#[cfg(not(test))]
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            report(error.as_ref());
            std::process::ExitCode::FAILURE
        }
    }
}

// the test that includes this file prints freely (clippy.toml), so only the example expects it
#[cfg_attr(
    not(test),
    expect(clippy::print_stderr, reason = "an example without a log subscriber")
)]
fn report(error: &dyn Error) {
    eprintln!("toplevel: {error}");
    let mut source = error.source();
    while let Some(error) = source {
        eprintln!("  caused by: {error}");
        source = error.source();
    }
}

/// One line for whoever watches the example, or the test that runs it.
// the test that includes this file prints freely (clippy.toml), so only the example expects it
#[cfg_attr(
    not(test),
    expect(clippy::print_stderr, reason = "an example without a log subscriber")
)]
fn say(line: &str) {
    eprintln!("{line}");
}

/// Runs the example with `args` as its command line, `--lock` and the others of the header.
pub(crate) fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    let platform = WaylandPlatform::new(atria_wayland::Renderer::Software)?;
    let handle = platform.handle();
    slint::platform::set_platform(Box::new(platform))?;

    let decorations = if has("--server-decorations") {
        Decorations::Server
    } else {
        Decorations::Client
    };
    let dialog = Rc::new(dialog(&handle, decorations, has("--inhibit"))?);
    let _tiled = if has("--lock") {
        lock_then_show(&handle, &dialog);
        None
    } else {
        dialog.show()?;
        let tiled = tiled(&handle)?;
        tiled.show()?;
        say("ready");
        Some(tiled)
    };
    slint::run_event_loop_until_quit()?;
    Ok(())
}

fn dialog(
    handle: &Handle,
    decorations: Decorations,
    inhibit: bool,
) -> Result<Dialog, Box<dyn Error>> {
    let dialog = Dialog::new()?;
    handle.set_toplevel(
        dialog.window(),
        ToplevelConfig {
            app_id: "example-dialog".into(),
            floating: true,
            decorations,
        },
    )?;
    handle.set_idle_inhibit(dialog.window(), inhibit)?;
    handle.on_keyboard(dialog.window(), |has| {
        say(&format!("dialog keyboard: {has}"));
    })?;
    dialog.on_typed(|text| say(&format!("typed: {text}")));
    dialog.on_picked(|value| say(&format!("picked: {value}")));
    dialog.window().on_close_requested(|| {
        say("close requested: example-dialog");
        CloseRequestResponse::HideWindow
    });
    announce_renders("example-dialog", &dialog.as_weak());
    Ok(dialog)
}

fn tiled(handle: &Handle) -> Result<Tiled, Box<dyn Error>> {
    let tiled = Tiled::new()?;
    handle.set_toplevel(
        tiled.window(),
        ToplevelConfig {
            app_id: "example-tiled".into(),
            ..ToplevelConfig::default()
        },
    )?;
    tiled.window().on_close_requested(|| {
        say("close requested: example-tiled");
        CloseRequestResponse::KeepWindowShown
    });
    announce_renders("example-tiled", &tiled.as_weak());
    Ok(tiled)
}

/// Says the size and scale a window rendered at, each time they change.
fn announce_renders<C: ComponentHandle + 'static>(name: &'static str, window: &slint::Weak<C>) {
    let Some(component) = window.upgrade() else {
        return;
    };
    let weak = window.clone();
    let last = Cell::new(None);
    let announced = component.window().set_rendering_notifier(move |state, _| {
        if !matches!(state, RenderingState::AfterRendering) {
            return;
        }
        let Some(component) = weak.upgrade() else {
            return;
        };
        let size = component.window().size();
        let scale = component.window().scale_factor();
        let seen = (size.width, size.height, scale.to_bits());
        if last.replace(Some(seen)) != Some(seen) {
            say(&format!(
                "rendered {name} {}x{} @{scale}",
                size.width, size.height
            ));
        }
    });
    if announced.is_err() {
        say(&format!("no rendering notifier for {name}"));
    }
}

/// Locks the session once the outputs are known, with a lock window on each, and shows the dialog
/// when the compositor has locked it. Escape typed into a lock window unlocks.
fn lock_then_show(handle: &Handle, dialog: &Rc<Dialog>) {
    let locks: Rc<RefCell<BTreeMap<String, Lock>>> = Rc::default();
    let asked = Rc::new(Cell::new(false));
    handle.on_outputs_changed({
        let handle = handle.clone();
        let locks = Rc::clone(&locks);
        let asked = Rc::clone(&asked);
        move || {
            if let Err(error) = lock_outputs(&handle, &mut locks.borrow_mut(), &asked) {
                report(error.as_ref());
            }
        }
    });
    handle.watch_lock({
        let dialog = Rc::clone(dialog);
        move |state| {
            say(&format!("lock: {state:?}"));
            if state == LockState::Locked
                && let Err(error) = dialog.show()
            {
                report(&error);
            }
            ControlFlow::Continue(())
        }
    });
    handle.watch_lock_screen(|screen| {
        if screen.keyboard_elsewhere {
            say("keyboard elsewhere");
        }
        ControlFlow::Continue(())
    });
}

fn lock_outputs(
    handle: &Handle,
    locks: &mut BTreeMap<String, Lock>,
    asked: &Cell<bool>,
) -> Result<(), Box<dyn Error>> {
    for output in handle.outputs() {
        if locks.contains_key(&output.name) {
            continue;
        }
        let lock = Lock::new()?;
        lock.set_output(output.name.as_str().into());
        handle.set_lock_output(lock.window(), &output.name)?;
        lock.on_key({
            let handle = handle.clone();
            move |text| {
                say(&format!("lock key: {text}"));
                if text == "\u{1b}" {
                    handle.unlock_session();
                }
            }
        });
        lock.show()?;
        locks.insert(output.name, lock);
    }
    if !asked.replace(true) {
        handle.lock_session()?;
    }
    Ok(())
}
