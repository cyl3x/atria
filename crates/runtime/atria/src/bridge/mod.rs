//! The windows of a config compiled by slint-interpreter: the framework's [`WindowKind`] and
//! [`ShellWindow`] over component definitions and instances. A window connects the services'
//! globals its definition references ([`Services::connect`]) and settles its use of them after
//! each frame it draws.

mod drag_data;
#[cfg(test)]
mod focus_at_creation;
mod handlers;
mod placement;
mod settings;
mod shell_window;
#[cfg(test)]
mod shown_while;
#[cfg(test)]
pub(crate) mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use atria_core::Diagnostic;
use atria_framework::{Placement, ShellWindow, WindowKind, WindowRole};
use atria_ipc::{ErrorCode, Handler, Refusal, Response};
use atria_wayland::Output;
use i_slint_compiler::{langtype::Type, native_class::PropertyVisibility};
use i_slint_core::properties::ChangeTracker;
use slint::{ComponentHandle, Model, PlatformError};
use slint_interpreter::{ComponentDefinition, ComponentInstance, Value};

use crate::areas::{self, Wanted};
use crate::commands::{self, Commands};
use crate::deferrals::{Deferrals, Scope};
use crate::navigation::Navigator;
use crate::services::{References, Services, Use, lists};
use crate::shared::Shared;
use crate::{heap, stats};
use placement::{CLOSE_RESPONSES, POINTER_INPUTS, Pointer, read_placement};
pub(crate) use placement::{Globals, decoded, layout_origin};
use settings::{SettingProperty, settings_of};
pub(crate) use settings::{from_toml, same_name};

/// What every window of a load shares.
pub(crate) struct Context {
    /// Where the windows' requests of the runtime go (`Shell.show`).
    pub(crate) commands: Commands,
    /// The services.
    pub(crate) services: Services,
    /// The handlers the services' events call: windows take them, `msg call` doesn't.
    pub(crate) events: BTreeSet<String>,
    /// The library's globals, which `settings.toml` never fills.
    pub(crate) library: Vec<&'static str>,
    /// The IPC calls whose handlers answer later.
    pub(crate) deferrals: Deferrals,
    /// The config's `State` and `Saved`, the same in every window and kept across reloads;
    /// `None` where nothing is kept, as for `atria check`.
    pub(crate) shared: Option<Shared>,
    /// The config directory, absolute: what `Shell.config-dir` reads.
    pub(crate) config_dir: std::path::PathBuf,
}

/// A window the config declares: a component `shell.slint` exports.
pub(crate) struct Kind {
    definition: ComponentDefinition,
    context: Rc<Context>,
    references: Rc<References>,
    /// The window's public callbacks, sorted: the definition says them once for every window.
    handlers: Rc<[Handler]>,
    /// Whether the definition has a `BlurArea` or an `InputRegion`.
    wanted: Wanted,
}

impl Kind {
    pub(crate) fn new(definition: ComponentDefinition, context: Rc<Context>) -> Self {
        let references = Rc::new(context.services.references(&definition));
        let handlers = callbacks(&definition).into();
        let globals = definition.referenced_globals();
        let has = |name: &str| globals.iter().any(|global| global == name);
        let wanted = Wanted {
            blur: has(areas::BLUR_GLOBAL),
            input: has(areas::INPUT_GLOBAL),
        };
        Self {
            definition,
            context,
            references,
            handlers,
            wanted,
        }
    }

    /// A window of this kind, before the framework takes it as a [`ShellWindow`].
    ///
    /// # Errors
    ///
    /// When Slint can't create the window, or the component isn't one of the library's windows.
    pub(crate) fn build(&self) -> Result<Window, PlatformError> {
        let before = (heap::usage(), stats::procfs::rss_anon());
        // `init` runs once the callbacks it may call are implemented: a call to an unconnected
        // callback is lost
        let instance = self.definition.create_with_deferred_init()?;
        connect_requests(&instance, &self.context.commands);
        set_global(
            &instance,
            "Shell",
            "config-dir",
            Value::String(self.context.config_dir.to_string_lossy().as_ref().into()),
        );
        drag_data::connect(&instance);
        let ipc_scope = connect_ipc(&instance, &self.context.deferrals);
        let uses = self
            .context
            .services
            .connect(&instance, &self.references.connects);
        if self
            .definition
            .globals()
            .any(|global| global == lists::GLOBAL)
        {
            lists::connect(&instance, lists::GLOBAL);
        }
        // before `init`, which then reads the kept values
        if let Some(shared) = &self.context.shared {
            shared.attach(&instance);
        }
        instance.run_deferred_init();
        // the instance and the window adapter the interpreter makes with it
        let creation = Creation {
            heap: before
                .0
                .zip(heap::usage())
                .map(|(before, after)| difference(before.in_use, after.in_use)),
            rss: Some(difference(before.1, stats::procfs::rss_anon())),
        };
        // the library's windows fill Placement in their init; others leave its namespace empty
        let placement = read_placement(&instance).ok_or_else(|| {
            PlatformError::Other(format!(
                "`{}` inherits none of `LayerWindow`, `NormalWindow`, `LockWindow` and `Logic`",
                self.definition.name()
            ))
        })?;
        self.context.services.saw_kind(placement.role);
        if placement.is_normal() {
            route_close_requests(&instance);
        }
        let mut window = Window::new(instance, placement, self, uses, (creation, ipc_scope));
        // a window that doesn't bind `shown-while` never has an edge
        if window.placement.starts_hidden {
            window.follow_shown_while(&self.context.commands);
        }
        Ok(window)
    }
}

impl WindowKind for Kind {
    fn name(&self) -> &str {
        self.definition.name()
    }

    fn create(&self) -> Result<Rc<dyn ShellWindow>, PlatformError> {
        Ok(Rc::new(self.build()?))
    }
}

/// The public callbacks of a definition's root, sorted: the IPC handlers and the handlers of the
/// services' events. The window's own events (`close-requested`, `shown`, `hidden`) are left out.
fn callbacks(definition: &ComponentDefinition) -> Vec<Handler> {
    let mut handlers: Vec<Handler> = definition
        .properties_and_callbacks()
        .filter_map(|(name, (ty, _))| match ty {
            Type::Callback(function)
                if ![CLOSE_REQUESTED, SHOWN, HIDDEN].contains(&name.as_str()) =>
            {
                Some(handlers::handler(&name, definition.name(), &function))
            }
            _ => None,
        })
        .collect();
    handlers.sort_by(|a, b| a.name.cmp(&b.name));
    handlers
}

/// Implements the `Shell` and `Surface` callbacks that show and hide windows in `instance`: they
/// queue a request for the runtime.
fn connect_requests(instance: &ComponentInstance, commands: &Commands) {
    let requests: [(&str, Request); 3] = [
        ("show", commands::Command::Show),
        ("hide", commands::Command::Hide),
        ("toggle", commands::Command::Toggle),
    ];
    for (callback, command) in requests {
        let commands = commands.clone();
        let weak = instance.as_weak();
        let handled = instance.set_global_callback("Surface", callback, move |_| {
            if let Some(instance) = weak.upgrade()
                && let Ok(Value::String(namespace)) =
                    instance.get_global_property("Placement", "namespace")
            {
                commands.send(command(namespace.to_string(), own_output(&instance)));
            }
            Value::Void
        });
        log_unhandled("Surface", callback, handled);
    }
    let with_argument = commands.clone();
    let shown_with = instance.set_global_callback("Shell", "show-with", move |args| {
        if let [Value::String(namespace), Value::String(argument)] = args {
            with_argument.send(commands::Command::ShowWith(
                namespace.to_string(),
                argument.to_string(),
            ));
        }
        Value::Void
    });
    log_unhandled("Shell", "show-with", shown_with);
    for (callback, command) in requests {
        let commands = commands.clone();
        let handled = instance.set_global_callback("Shell", callback, move |args| {
            if let Some(Value::String(namespace)) = args.first() {
                commands.send(command(namespace.to_string(), None));
            }
            Value::Void
        });
        log_unhandled("Shell", callback, handled);
    }
    let reload = commands.clone();
    let reloaded = instance.set_global_callback("Shell", "reload", move |_| {
        reload.send(commands::Command::ReloadAsked);
        Value::Void
    });
    log_unhandled("Shell", "reload", reloaded);
    let on_output: [(&str, Request); 3] = [
        ("show-on", commands::Command::Show),
        ("hide-on", commands::Command::Hide),
        ("toggle-on", commands::Command::Toggle),
    ];
    for (callback, command) in on_output {
        let commands = commands.clone();
        let handled = instance.set_global_callback("Shell", callback, move |args| {
            if let [Value::String(namespace), Value::String(output)] = args {
                commands.send(command(namespace.to_string(), Some(output.to_string())));
            }
            Value::Void
        });
        log_unhandled("Shell", callback, handled);
    }
}

/// Logs a library global's callback the runtime couldn't implement: the library and the runtime
/// disagree.
fn log_unhandled(
    global: &str,
    callback: &str,
    result: Result<(), slint_interpreter::SetCallbackError>,
) {
    if let Err(error) = result {
        tracing::error!(
            global,
            callback,
            error = &error as &dyn std::error::Error,
            "implementing a library global"
        );
    }
}

/// What `after` holds more than `before`, as a signed number of bytes.
fn difference(before: u64, after: u64) -> i64 {
    if after >= before {
        i64::try_from(after - before).unwrap_or(i64::MAX)
    } else {
        i64::try_from(before - after).map_or(i64::MIN, |less| -less)
    }
}

/// What creating a window cost, in heap and in anonymous resident memory; `None` where it wasn't
/// measured. Other threads' allocations meanwhile are in both.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Creation {
    heap: Option<i64>,
    rss: Option<i64>,
}

/// Implements the `Ipc` global's callbacks in `instance`, when its config has the global. The
/// returned scope ends the calls the window deferred when the window is dropped.
fn connect_ipc(instance: &ComponentInstance, deferrals: &Deferrals) -> Option<Scope> {
    if !instance
        .definition()
        .globals()
        .any(|global| global == "Ipc")
    {
        return None;
    }
    let scope = deferrals.scope();
    let id_of = |args: &[Value]| match args.first() {
        // ids are whole numbers well within f64's exact range
        #[expect(clippy::cast_possible_truncation, reason = "ids come from `defer`")]
        Some(Value::Number(id)) => *id as i64,
        _ => 0,
    };
    let text_of = |args: &[Value]| match args.get(1) {
        Some(Value::String(text)) => text.to_string(),
        _ => String::new(),
    };
    let connected = [
        ("defer", {
            let (deferrals, scope) = (deferrals.clone(), scope.id());
            Box::new(move |_: &[Value]| {
                #[expect(clippy::cast_precision_loss, reason = "ids stay far below 2^53")]
                Value::Number(deferrals.defer(scope) as f64)
            }) as Box<dyn Fn(&[Value]) -> Value>
        }),
        ("reply", {
            let deferrals = deferrals.clone();
            Box::new(move |args: &[Value]| {
                let value = text_of(args);
                deferrals.answer(
                    id_of(args),
                    Response::value((!value.is_empty()).then_some(value)),
                );
                Value::Void
            })
        }),
        ("fail", {
            let deferrals = deferrals.clone();
            Box::new(move |args: &[Value]| {
                deferrals.answer(
                    id_of(args),
                    Response::error(ErrorCode::HandlerFailed, text_of(args)),
                );
                Value::Void
            })
        }),
    ];
    for (callback, handler) in connected {
        let handled = instance.set_global_callback("Ipc", callback, move |args| handler(args));
        log_unhandled("Ipc", callback, handled);
    }
    Some(scope)
}

type AfterNextFrame = dyn Fn(&slint::Window, Box<dyn FnOnce()>);

type Redraw = Rc<dyn Fn(&slint::Window)>;

/// Settles the window's uses after every frame it commits, and has the `Logic` windows walked
/// then: a click or an animation that changed what an `if` in one reads draws a frame somewhere.
/// The hook arms itself again, so a window that draws nothing costs nothing.
fn settle_each_frame(after_next_frame: &Rc<AfterNextFrame>, window: &Rc<WindowUses>) {
    let Some(instance) = window.instance.upgrade() else {
        return;
    };
    let after = Rc::clone(after_next_frame);
    let again = Rc::clone(window);
    after_next_frame(
        instance.window(),
        Box::new(move || {
            again.settle();
            again.services.walk_logic_soon();
            settle_each_frame(&after, &again);
        }),
    );
}

/// A window's uses of the services' globals, which its frame hooks settle.
pub(crate) struct WindowUses {
    instance: slint::Weak<ComponentInstance>,
    services: Services,
    uses: Vec<Rc<Use>>,
}

impl WindowUses {
    /// Reads what the window does with the globals now, and sends the services whose demand
    /// changed what all windows want together.
    pub(crate) fn settle(&self) {
        // shown, and the frame that makes `Surface.visible` true is still to come; looked up only
        // while a hold hands over, so a settle costs nothing more otherwise
        let unsettled = self.handing_over()
            && self.instance.upgrade().is_some_and(|instance| {
                global_bool(&instance, "Surface", "shown")
                    && !global_bool(&instance, "Surface", "visible")
            });
        let changed: Vec<usize> = self
            .uses
            .iter()
            .filter(|usage| usage.settle_while(unsettled))
            .inspect(|usage| self.announce(usage))
            .map(|usage| usage.service)
            .collect();
        self.services.recompute_all(changed);
    }

    /// Tells the tests what the window counts of `usage`'s global now.
    fn announce(&self, usage: &Use) {
        if tracing::enabled!(target: "atria_test", tracing::Level::INFO) {
            let reads = usage.demand(&|property| self.services.property_name(property));
            tracing::info!(
                target: "atria_test",
                event = "window_counted",
                global = usage.global,
                reads = reads.join(","),
            );
        }
    }

    /// Whether a hold's count waits for the window's settle.
    pub(crate) fn handing_over(&self) -> bool {
        self.uses.iter().any(|usage| usage.handing_over())
    }

    /// Sets whether the window counts: it does while shown, or as a `Logic`.
    fn set_counting(&self, counting: bool) {
        let changed: Vec<usize> = self
            .uses
            .iter()
            .filter(|usage| usage.set_counting(counting))
            .inspect(|usage| self.announce(usage))
            .map(|usage| usage.service)
            .collect();
        self.services.recompute_all(changed);
    }
}

impl Drop for WindowUses {
    fn drop(&mut self) {
        // a window that goes takes what it wanted along
        self.set_counting(false);
    }
}

impl Window {
    /// Implements `FrameClock.await-frame` for this window and settles its uses after every frame
    /// it draws. `after_next_frame` runs a hook after the window's next committed frame; `redraw`
    /// asks for a frame. Calls between two frames share one hook, which adds one to
    /// `FrameClock.frames`. Creation counts as a first call: an `init` that called it ran before
    /// it was implemented.
    pub(crate) fn connect_frames(
        &self,
        after_next_frame: impl Fn(&slint::Window, Box<dyn FnOnce()>) + 'static,
        redraw: impl Fn(&slint::Window) + 'static,
    ) {
        let after_next_frame: Rc<AfterNextFrame> = Rc::new(after_next_frame);
        *self.after_frame.borrow_mut() = Some(Rc::clone(&after_next_frame));
        *self.redraw.borrow_mut() = Some(Rc::new(redraw));
        let waiting = Rc::new(Cell::new(false));
        let weak = self.instance.as_weak();
        let for_uses = Rc::clone(&after_next_frame);
        let await_frame: Rc<dyn Fn()> = Rc::new(move || {
            if waiting.get() {
                return;
            }
            let Some(instance) = weak.upgrade() else {
                return;
            };
            waiting.set(true);
            let (weak, waiting) = (weak.clone(), Rc::clone(&waiting));
            after_next_frame(
                instance.window(),
                Box::new(move || {
                    waiting.set(false);
                    let Some(instance) = weak.upgrade() else {
                        return;
                    };
                    let frames = match instance.get_global_property("FrameClock", "frames") {
                        Ok(Value::Number(frames)) => frames,
                        _ => 0.0,
                    };
                    set_global(
                        &instance,
                        "FrameClock",
                        "frames",
                        Value::Number(frames + 1.0),
                    );
                }),
            );
        });
        let implemented = self
            .instance
            .set_global_callback("FrameClock", "await-frame", {
                let await_frame = Rc::clone(&await_frame);
                move |_| {
                    await_frame();
                    Value::Void
                }
            });
        if let Err(error) = implemented {
            tracing::error!(
                error = &error as &dyn std::error::Error,
                "implementing FrameClock.await-frame"
            );
            return;
        }
        await_frame();
        settle_each_frame(&for_uses, &self.uses);
    }

    /// Reads what the window does with the services' globals now: after a frame, and for a
    /// `Logic`, which never draws one, after each command and each frame of another window.
    pub(crate) fn settle(&self) {
        self.uses.settle();
    }

    /// Builds the rows of the repeaters of a window without a surface. Slint does that before it
    /// draws or dispatches an event, which such a window never does; so an `if` that a command
    /// toggled takes effect at once, and a layout in it that counts rows sees them.
    pub(crate) fn instantiate(&self) {
        if let Some(component) =
            i_slint_core::window::WindowInner::from_pub(self.instance.window()).try_component()
        {
            i_slint_core::item_tree::ensure_item_tree_instantiated(&component);
        }
    }

    /// Whether the window is shown on a surface (a `Logic` window never is) and its definition
    /// references `global`.
    pub(crate) fn shows(&self, global: &str) -> bool {
        self.shown.get()
            && !matches!(self.placement.role, WindowRole::Logic)
            && self.references.all.contains(global)
    }

    /// Whether the window is shown and counts a call of `global`: a query, a rate ask, or a
    /// function that reads its properties.
    pub(crate) fn counts_calls(&self, global: &str) -> bool {
        self.shows(global)
            && self
                .uses()
                .iter()
                .any(|usage| usage.global == global && usage.counts_calls())
    }

    /// Calls the window's handler `name` of a service's event with `arguments`, which are of the
    /// handler's own types; `None` when the window doesn't declare it.
    pub(crate) fn deliver(
        &self,
        name: &str,
        arguments: &[Value],
    ) -> Option<Result<String, Refusal>> {
        let at = self
            .handlers
            .binary_search_by(|handler| handler.name.as_str().cmp(name))
            .ok()?;
        let handler = self.handlers.get(at)?;
        // the interpreter checks no argument and panics on a mismatch
        let fits = handler.parameters.len() == arguments.len()
            && handler
                .parameters
                .iter()
                .zip(arguments)
                .all(|(parameter, argument)| fits(&parameter.ty, argument));
        if !fits {
            return Some(Err(Refusal::new(
                ErrorCode::BadArguments,
                format!(
                    "`{name}` doesn't take the event's arguments: {}",
                    handler.usage()
                ),
            )));
        }
        Some(
            self.instance
                .invoke(name, arguments)
                .map(handlers::text)
                .map_err(|error| {
                    Refusal::new(ErrorCode::HandlerFailed, format!("`{name}`: {error}"))
                }),
        )
    }

    /// Sets `Screen.focused` for the output `focused`, which the compositor's backend says has
    /// the focus; false while the window's output is unknown.
    pub(crate) fn set_focused_output(&self, focused: Option<&str>) {
        let Ok(Value::String(name)) = self.instance.get_global_property("Screen", "name") else {
            return;
        };
        let here = !name.is_empty() && focused == Some(name.as_str());
        set_global(&self.instance, "Screen", "focused", Value::Bool(here));
    }

    /// Keeps `Screen` as the output the platform says the window's surface is on, for a window
    /// that isn't per output.
    pub(crate) fn connect_output(&self, platform: &atria_wayland::Handle) {
        let weak = self.instance.as_weak();
        let per_output = Rc::clone(&self.per_output);
        let context = Rc::clone(&self.context);
        let hooked = platform.on_output(self.instance.window(), move |output| {
            if per_output.get() {
                return;
            }
            if let Some(instance) = weak.upgrade() {
                match output {
                    Some(output) => {
                        let focused = is_focused(&context, &output.name);
                        fill_screen(&instance, &output, focused);
                    }
                    None => clear_screen(&instance),
                }
            }
        });
        if let Err(error) = hooked {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no output to follow in this window"
            );
        }
    }

    /// Keeps `Surface.keyboard-focused` as the platform says the window has the keyboard, and
    /// implements `Keyboard.dismiss`, `send`, `press` and `release`.
    pub(crate) fn connect_keyboard(&self, platform: &atria_wayland::Handle) {
        let weak = self.instance.as_weak();
        let hooked = platform.on_keyboard(self.instance.window(), move |has| {
            if let Some(instance) = weak.upgrade() {
                set_global(&instance, "Surface", "keyboard-focused", Value::Bool(has));
            }
        });
        if let Err(error) = hooked {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no keyboard to follow in this window"
            );
        }
        let dismissing = platform.clone();
        let implemented = self
            .instance
            .set_global_callback("Keyboard", "dismiss", move |_| {
                dismissing.dismiss_touch_typing();
                Value::Void
            });
        log_unhandled("Keyboard", "dismiss", implemented);
        crate::keys::connect(&self.instance, platform);
    }

    /// Gives the window a keyboard cursor if it sets `key-navigation`, which is read now. The
    /// platform hands the cursor every key before Slint gets it.
    pub(crate) fn connect_key_navigation(&self, platform: &atria_wayland::Handle) {
        // a `key-navigation` bound to a setting reaches Placement through its `changed` handler
        ChangeTracker::run_change_handlers();
        if !global_bool(&self.instance, "Placement", KEY_NAVIGATION) {
            return;
        }
        let navigator = Rc::new(Navigator::new(&self.instance));
        navigator.connect_reset();
        let hook = Rc::clone(&navigator);
        match platform.set_input_hook(self.instance.window(), move |window, input| {
            hook.handle(window, input)
        }) {
            Ok(()) => *self.navigation.borrow_mut() = Some(navigator),
            Err(error) => tracing::warn!(
                error = &error as &dyn std::error::Error,
                "setting up key navigation"
            ),
        }
    }

    /// Keeps `Surface.pointer-over` as the platform says the pointer is over the window.
    pub(crate) fn connect_pointer_over(&self, platform: &atria_wayland::Handle) {
        let weak = self.instance.as_weak();
        let hooked = platform.on_pointer_over(self.instance.window(), move |over| {
            if let Some(instance) = weak.upgrade() {
                set_global(&instance, "Surface", "pointer-over", Value::Bool(over));
            }
        });
        if let Err(error) = hooked {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no pointer to follow in this window"
            );
        }
    }

    /// Sets `Pointer` to what each scroll event is, before the window gets the event.
    pub(crate) fn connect_pointer_scroll(&self, platform: &atria_wayland::Handle) {
        let weak = self.instance.as_weak();
        let hooked = platform.on_scroll(self.instance.window(), move |scroll| {
            if let Some(instance) = weak.upgrade() {
                set_global(
                    &instance,
                    "Pointer",
                    "scroll-source",
                    Value::EnumerationValue(
                        "PointerScrollSource".to_owned(),
                        scroll_source_name(scroll.source).to_owned(),
                    ),
                );
                set_global(
                    &instance,
                    "Pointer",
                    "scroll-stopped",
                    Value::Bool(scroll.stopped),
                );
            }
        });
        if let Err(error) = hooked {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no pointer to follow in this window"
            );
        }
    }

    /// Keeps `BlurAreas.active` as the platform says the compositor can blur the window, and
    /// before each frame gives the platform what the window's `BlurArea`s (and its popups') and
    /// `InputRegion`s are. Nothing for what the window's definition has none of.
    pub(crate) fn connect_areas(&self, platform: &atria_wayland::Handle) {
        let wanted = self.wanted;
        if !wanted.blur && !wanted.input {
            return;
        }
        let weak = self.instance.as_weak();
        let handle = platform.clone();
        let followed = if wanted.blur {
            let weak = weak.clone();
            platform.on_blur_active(self.instance.window(), move |active| {
                if let Some(instance) = weak.upgrade() {
                    set_global(&instance, "BlurAreas", "active", Value::Bool(active));
                }
            })
        } else {
            Ok(())
        };
        let kinds = RefCell::new(areas::Kinds::default());
        let hooked = followed.and_then(|()| {
            platform.before_frame(self.instance.window(), move |window| {
                let Some(instance) = weak.upgrade() else {
                    return;
                };
                // a popup has no input region of its own
                let takes = wanted.input
                    && std::ptr::eq(instance.window(), window)
                    && takes_input_regions(&instance);
                let found = areas::find(
                    window,
                    Wanted {
                        input: takes,
                        ..wanted
                    },
                    &mut kinds.borrow_mut(),
                );
                let blur = wanted
                    .blur
                    .then(|| handle.set_blur_regions(window, found.blur));
                let input = takes.then(|| handle.set_input_region(window, Some(found.input)));
                for error in [blur, input].into_iter().flatten().filter_map(Result::err) {
                    tracing::debug!(
                        error = &error as &dyn std::error::Error,
                        "no area to set in this window"
                    );
                }
            })
        });
        if let Err(error) = hooked {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no areas to follow in this window"
            );
        }
    }

    /// Hides the window when an Escape reaches it and no element accepts it, if it sets
    /// `escape-hides`, which is read now.
    pub(crate) fn connect_escape_hides(
        &self,
        platform: &atria_wayland::Handle,
        commands: &Commands,
    ) {
        // an `escape-hides` bound to a setting reaches Placement through its `changed` handler
        ChangeTracker::run_change_handlers();
        if !global_bool(&self.instance, "Placement", "escape-hides") {
            return;
        }
        let namespace = self.placement.layer.namespace.clone();
        let commands = commands.clone();
        let weak = self.instance.as_weak();
        let hooked = platform.on_unhandled_escape(self.instance.window(), move || {
            let output = weak.upgrade().and_then(|instance| own_output(&instance));
            commands.send(commands::Command::Hide(namespace.clone(), output));
        });
        if let Err(error) = hooked {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no escape to follow in this window"
            );
        }
    }

    /// The window's uses of the services' globals.
    pub(crate) fn uses(&self) -> &[Rc<Use>] {
        &self.uses.uses
    }

    /// The window as `msg stats` names it: its namespace, with `@output` for one of a
    /// per-output kind.
    pub(crate) fn label(&self) -> String {
        let namespace = &self.placement.layer.namespace;
        match own_output(&self.instance) {
            Some(output) => format!("{namespace}@{output}"),
            None => namespace.clone(),
        }
    }

    /// The component instance: for element queries, and for tests that read what a binding set.
    pub(crate) fn instance(&self) -> &ComponentInstance {
        &self.instance
    }
}

/// Whether `value` can be an argument of the Slint type `ty`, as far as its kind says.
fn fits(ty: &str, value: &Value) -> bool {
    match ty {
        "int" | "float" | "duration" | "length" | "angle" => matches!(value, Value::Number(_)),
        "string" => matches!(value, Value::String(_)),
        "bool" => matches!(value, Value::Bool(_)),
        _ if ty.starts_with('[') => matches!(value, Value::Model(_)),
        _ => !matches!(value, Value::Number(_) | Value::String(_) | Value::Bool(_)),
    }
}

/// A struct's field, or `None` when `value` isn't a struct or lacks it.
pub(crate) fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    match value {
        Value::Struct(fields) => fields.get_field(name),
        _ => None,
    }
}

/// Whether the library global's property is `true`; `false` for anything else, a missing
/// property included.
pub(crate) fn global_bool(instance: &ComponentInstance, global: &str, property: &str) -> bool {
    matches!(
        instance.get_global_property(global, property),
        Ok(Value::Bool(true))
    )
}

/// The variant of the library's `PointerScrollSource` for `source`.
const fn scroll_source_name(source: atria_wayland::ScrollSource) -> &'static str {
    match source {
        atria_wayland::ScrollSource::Wheel => "wheel",
        atria_wayland::ScrollSource::Finger => "finger",
        atria_wayland::ScrollSource::Continuous => "continuous",
    }
}

/// Fills `Screen` with `output`.
fn fill_screen(instance: &ComponentInstance, output: &Output, focused: bool) {
    let set = |property, value| set_global(instance, "Screen", property, value);
    set("name", Value::String(output.name.as_str().into()));
    set("scale", Value::Number(output.scale));
    set("x", Value::Number(f64::from(output.x)));
    set("y", Value::Number(f64::from(output.y)));
    set("width", Value::Number(f64::from(output.width)));
    set("height", Value::Number(f64::from(output.height)));
    set("output-known", Value::Bool(true));
    set("focused", Value::Bool(focused));
}

/// Whether the output called `name` is the one the compositor's backend says has the focus.
fn is_focused(context: &Context, name: &str) -> bool {
    context.services.focused_output().as_deref() == Some(name)
}

/// Empties `Screen`, as before the compositor said where the window is.
fn clear_screen(instance: &ComponentInstance) {
    let set = |property, value| set_global(instance, "Screen", property, value);
    set("name", Value::String(String::new().into()));
    for property in ["scale", "x", "y", "width", "height"] {
        set(property, Value::Number(0.0));
    }
    set("output-known", Value::Bool(false));
    set("focused", Value::Bool(false));
}

/// Whether two values show the same: lists by their rows, where `Value`'s own equality asks
/// whether they are the same model.
pub(crate) fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Struct(a), Value::Struct(b)) => {
            a.iter().count() == b.iter().count()
                && a.iter()
                    .all(|(name, value)| b.get_field(name).is_some_and(|other| same(value, other)))
        }
        (Value::Model(a), Value::Model(b)) => {
            a == b
                || a.row_count() == b.row_count()
                    && a.iter().zip(b.iter()).all(|(a, b)| same(&a, &b))
        }
        _ => a == b,
    }
}

/// Turns a `Shell` or `Surface` callback's namespace and output into the command for the runtime.
type Request = fn(String, Option<String>) -> commands::Command;

/// The output a request of the window itself concerns: its own for a `per-output` window, none
/// for any other window, whose request concerns the one window.
fn own_output(instance: &ComponentInstance) -> Option<String> {
    if !global_bool(instance, "Placement", "per-output") {
        return None;
    }
    match instance.get_global_property("Screen", "name") {
        Ok(Value::String(name)) if !name.is_empty() => Some(name.to_string()),
        _ => None,
    }
}

/// Whether the window's pointer input is its `InputRegion`s now: it asks for that and is shown and
/// not fading out.
fn takes_input_regions(instance: &ComponentInstance) -> bool {
    let pointer = instance
        .get_global_property("Placement", "pointer-input")
        .ok();
    matches!(decoded(&POINTER_INPUTS, pointer), Some(Pointer::Regions))
        && global_bool(instance, "Surface", "visible")
}

/// A window of the config, as the runtime reaches it through [`ShellWindow::as_any`].
pub(crate) struct Window {
    instance: ComponentInstance,
    placement: Placement,
    /// What `settings.toml` can set: the `Settings` global's properties, as they were before
    /// any file set them.
    settings: Vec<SettingProperty>,
    /// The `Settings` properties the last settings set, which go back to their value from
    /// before any file when a later file doesn't set them.
    set_settings: RefCell<BTreeSet<String>>,
    /// What every window of the load shares.
    context: Rc<Context>,
    /// The window's public callbacks, sorted.
    handlers: Rc<[Handler]>,
    /// The properties of other globals that tables of `settings.toml` filled, with their values
    /// before any file did, by global and property.
    filled: RefCell<BTreeMap<(String, String), Value>>,
    /// Queues [`commands::Command::PlacementChanged`] when the window's placement, as it reads
    /// now, changes; kept for as long as the window lives.
    _placement_changes: ChangeTracker,
    /// What this window does with the services' globals.
    uses: Rc<WindowUses>,
    /// The globals its definition references.
    references: Rc<References>,
    /// Whether its definition has a `BlurArea` or an `InputRegion`.
    wanted: Wanted,
    /// Whether the runtime has shown the window and not hidden it since.
    shown: Cell<bool>,
    /// Whether the `shown` event ran and the `hidden` event hasn't since.
    mapped: Cell<bool>,
    /// Changes whenever `Surface.visible` is set by a request, so that a hook waiting for a frame
    /// sees it's out of date.
    visibility: Rc<Cell<u64>>,
    /// Runs a hook after the window's next frame ([`Self::connect_frames`]).
    after_frame: RefCell<Option<Rc<AfterNextFrame>>>,
    /// Asks for a frame of the window ([`Self::connect_frames`]).
    redraw: RefCell<Option<Redraw>>,
    /// Asks the runtime to show and hide the window as its `shown-while` turns true and false;
    /// `Some` for a window that starts hidden.
    shown_while: Option<ChangeTracker>,
    /// Whether the window declares `forward-focus`, which gives its root the public function
    /// `focus`.
    forward_focus: bool,
    /// The element that had the focus when a hidden window was created, which is not the
    /// `forward-focus` target when a config's `init` focused another; its first show gives the
    /// focus back to it.
    created_focus: RefCell<Option<i_slint_core::item_tree::ItemWeak>>,
    /// Whether the runtime told the window its output ([`ShellWindow::set_output`]): a window
    /// that is on an output by its own placement follows nothing else.
    per_output: Rc<Cell<bool>>,
    /// What creating the window cost.
    creation: Creation,
    /// Ends the IPC calls this window deferred when it goes away.
    _ipc_scope: Option<Scope>,
    /// The keyboard cursor of a window with `key-navigation`.
    navigation: RefCell<Option<Rc<Navigator>>>,
}

impl Window {
    /// Wraps `instance`, a library window of `kind` whose `placement` was read when it was
    /// created, with its `uses` of the services' globals, what creating it cost, and the scope of
    /// the IPC calls it defers.
    fn new(
        instance: ComponentInstance,
        placement: Placement,
        kind: &Kind,
        uses: Vec<Rc<Use>>,
        (creation, ipc_scope): (Creation, Option<Scope>),
    ) -> Self {
        let commands = kind.context.commands.clone();
        let placement_changes = ChangeTracker::default();
        placement_changes.init(
            (instance.as_weak(), commands),
            |(instance, _)| {
                instance
                    .upgrade()
                    .and_then(|instance| read_placement(&instance))
            },
            |(_, commands), _| commands.send(commands::Command::PlacementChanged),
        );
        let forward_focus = instance
            .definition()
            .functions()
            .any(|function| function == FOCUS);
        let uses = Rc::new(WindowUses {
            instance: instance.as_weak(),
            services: kind.context.services.clone(),
            uses,
        });
        let window = Self {
            settings: settings_of(&instance),
            set_settings: RefCell::default(),
            context: Rc::clone(&kind.context),
            handlers: Rc::clone(&kind.handlers),
            filled: RefCell::default(),
            instance,
            placement,
            _placement_changes: placement_changes,
            uses,
            references: Rc::clone(&kind.references),
            wanted: kind.wanted,
            shown: Cell::new(false),
            mapped: Cell::new(false),
            visibility: Rc::default(),
            after_frame: RefCell::new(None),
            redraw: RefCell::new(None),
            shown_while: None,
            forward_focus,
            created_focus: RefCell::new(None),
            per_output: Rc::new(Cell::new(false)),
            creation,
            _ipc_scope: ipc_scope,
            navigation: RefCell::new(None),
        };
        // Slint focuses the target while it creates the window, and a focused text field blinks
        // its cursor even where nothing is shown
        if window.placement.starts_hidden {
            let focused = window.focus_item().map(|item| item.downgrade());
            window.focus(false);
            *window.created_focus.borrow_mut() = focused.filter(|_| window.forward_focus);
        }
        window
    }

    /// Fills `global`'s `in` and `in-out` properties from the fields of the table `key` of
    /// `settings.toml`, and notes in `filled` which it set. Returns what is wrong, one message
    /// each; a global the runtime or a script fills is refused whole, with one message.
    fn fill_global(
        &self,
        global: &str,
        key: &str,
        table: &toml::Table,
        filled: &mut BTreeSet<(String, String)>,
    ) -> Vec<Diagnostic> {
        let properties: Vec<_> = self
            .instance
            .definition()
            .global_properties_and_callbacks(global)
            .map(Iterator::collect)
            .unwrap_or_default();
        let runtime_filled = global == "Settings"
            || ["State", "Saved"].contains(&global)
            || self.context.library.contains(&global)
            || properties
                .iter()
                .any(|(name, _)| crate::services::scripts::reserved(name));
        if runtime_filled {
            return vec![
                Diagnostic::error(format!(
                    "the table `{key}` names `{global}`, which the runtime or a script fills"
                ))
                .note("settings fill only the config's own globals")
                .help("rename the table after a global of the config's own"),
            ];
        }
        let mut problems = Vec::new();
        for (field, value) in table {
            let Some((name, (ty, visibility))) = properties
                .iter()
                .find(|(name, _)| same_name(name, field))
                .filter(|(_, (ty, _))| !matches!(ty, Type::Callback(_) | Type::Function(_)))
            else {
                problems.push(Diagnostic::error(format!(
                    "`{key}.{field}` names no property of `{global}`"
                )));
                continue;
            };
            if !matches!(
                visibility,
                PropertyVisibility::Input | PropertyVisibility::InOut
            ) {
                problems.push(
                    Diagnostic::error(format!(
                        "`{key}.{field}` fills `{global}.{name}`, which is not an `in` property"
                    ))
                    .help(format!("declare `{name}` as `in` or `in-out`")),
                );
                continue;
            }
            let remembered = self
                .filled
                .borrow()
                .get(&(global.to_owned(), name.clone()))
                .cloned();
            let Some(default) =
                remembered.or_else(|| self.instance.get_global_property(global, name).ok())
            else {
                continue;
            };
            let path = format!("{key}.{field}");
            let mut messages = Vec::new();
            let converted = from_toml(value, ty, &default, &path, &mut messages);
            problems.extend(messages.into_iter().map(Diagnostic::error));
            let Some(converted) = converted else {
                continue;
            };
            match self.instance.set_global_property(global, name, converted) {
                Ok(()) => {
                    self.filled
                        .borrow_mut()
                        .entry((global.to_owned(), name.clone()))
                        .or_insert(default);
                    filled.insert((global.to_owned(), name.clone()));
                }
                Err(error) => problems.push(Diagnostic::error(format!("`{path}`: {error}"))),
            }
        }
        problems
    }

    /// With `focused`, gives the keyboard focus to the window's `forward-focus` target, unless an
    /// element has it already (a config that focused something before the show keeps it); the
    /// first show of a window created hidden gives it to the element a config's `init` focused
    /// then, if there was one. Without, takes it from whichever element has it. Nothing for a
    /// window without a target. A config's own `changed` handlers run after this.
    fn focus(&self, focused: bool) {
        if !self.forward_focus {
            return;
        }
        if focused {
            let created = self.created_focus.take().and_then(|item| item.upgrade());
            if self.focus_item().is_some() {
                return;
            }
            if let Some(item) = created {
                i_slint_core::window::WindowInner::from_pub(self.instance.window()).set_focus_item(
                    &item,
                    true,
                    i_slint_core::input::FocusReason::Programmatic,
                );
                return;
            }
            if let Err(error) = self.instance.invoke(FOCUS, &[]) {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "focusing a window's forward-focus"
                );
            }
        } else if let Some(item) = self.focus_item() {
            // `clear-focus` only clears the target, and the focus may have moved since
            i_slint_core::window::WindowInner::from_pub(self.instance.window()).set_focus_item(
                &item,
                false,
                i_slint_core::input::FocusReason::Programmatic,
            );
        }
    }

    /// Calls the window's callback `name` if it declares one.
    fn event(&self, name: &str) {
        if !self
            .instance
            .definition()
            .callbacks()
            .any(|callback| callback == name)
        {
            return;
        }
        if let Err(error) = self.instance.invoke(name, &[]) {
            tracing::error!(
                event = name,
                error = &error as &dyn std::error::Error,
                "running a window event"
            );
        }
    }

    /// The element of the window that has the keyboard focus. Slint's public API doesn't say, so
    /// this reads the window's focus item.
    fn focus_item(&self) -> Option<i_slint_core::items::ItemRc> {
        i_slint_core::window::WindowInner::from_pub(self.instance.window())
            .focus_item
            .borrow()
            .upgrade()
    }

    /// Queues [`commands::Command::Follow`] when the window's `shown-while` changes, from now on:
    /// the edges only, so a request in between stands until the next one.
    fn follow_shown_while(&mut self, commands: &Commands) {
        let tracker = ChangeTracker::default();
        tracker.init(
            (self.instance.as_weak(), commands.clone()),
            |(instance, _)| {
                instance
                    .upgrade()
                    .is_some_and(|instance| global_bool(&instance, "Placement", "shown-while"))
            },
            |(instance, commands), _holds| {
                let namespace = instance.upgrade().and_then(|instance| {
                    match instance.get_global_property("Placement", "namespace") {
                        Ok(Value::String(namespace)) => Some(namespace.to_string()),
                        _ => None,
                    }
                });
                if let (Some(namespace), Some(instance)) = (namespace, instance.upgrade()) {
                    commands.send(commands::Command::Follow(namespace, own_output(&instance)));
                }
            },
        );
        self.shown_while = Some(tracker);
    }

    /// Invalidates the hooks waiting to turn `Surface.visible` true, and returns the new epoch.
    fn restart_visibility(&self) -> u64 {
        let next = self.visibility.get().wrapping_add(1);
        self.visibility.set(next);
        next
    }
}

/// The `Placement` property that turns the keyboard cursor on.
const KEY_NAVIGATION: &str = "key-navigation";

/// The function Slint gives the root of a window with `forward-focus`.
const FOCUS: &str = "focus";

/// The callback a `NormalWindow` declares to be asked before it closes. The library can't declare
/// it: the interpreter exposes only what the config's own component declares, and Slint has none
/// of its own in `.slint`. It is an event of the window, not an IPC handler.
const CLOSE_REQUESTED: &str = "close-requested";

/// The events a window declares as callbacks of its own: the runtime calls them, so they are not
/// IPC handlers.
const SHOWN: &str = "shown";
const HIDDEN: &str = "hidden";

/// Makes the compositor's close requests (the title bar's button, `swaymsg kill`) run the window's
/// `close-requested` callback if it declares one: the window hides unless the callback answers
/// `CloseResponse.keep`.
fn route_close_requests(instance: &ComponentInstance) {
    if !instance
        .definition()
        .callbacks()
        .any(|name| name == CLOSE_REQUESTED)
    {
        return;
    }
    let weak = instance.as_weak();
    instance.window().on_close_requested(move || {
        let answer = weak
            .upgrade()
            .and_then(|instance| instance.invoke(CLOSE_REQUESTED, &[]).ok());
        decoded(&CLOSE_RESPONSES, answer).unwrap_or(slint::CloseRequestResponse::HideWindow)
    });
}

fn set_global(instance: &ComponentInstance, global: &str, property: &str, value: Value) {
    if let Err(error) = instance.set_global_property(global, property, value) {
        // the library and the runtime disagree: a test keeps them in step
        tracing::error!(
            global,
            property,
            error = &error as &dyn std::error::Error,
            "setting a library global"
        );
    }
}
