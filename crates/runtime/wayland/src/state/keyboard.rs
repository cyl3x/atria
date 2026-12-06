use super::{State, input_barred};
use crate::{
    KeyModifiers,
    keys::{self, KeyAction, Modifier, Tell},
    platform::{self, KeyLocks, LockState},
    popup::{self},
    repeat::Rate,
    window::{self, InputEvent, LayerWindow},
};
use slint::{
    SharedString,
    platform::{Key, WindowAdapter, WindowEvent, WindowEventDispatchResult},
};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers, RawModifiers, RepeatInfo,
};
use std::{
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{
        wl_callback::{self, WlCallback},
        wl_keyboard::WlKeyboard,
        wl_surface::WlSurface,
    },
};

/// Gives `window` a key press or release, and closes its popup when Escape reaches nothing in it.
fn dispatch_key(window: &LayerWindow, text: SharedString, pressed: bool) {
    if let Some(hook) = window.input_hook()
        && hook(
            window.window(),
            InputEvent::Key {
                text: &text,
                pressed,
                repeat: false,
            },
        )
    {
        return;
    }
    let owner = window.popup().and_then(window::Popup::owner);
    let escape = pressed
        && text == SharedString::from(Key::Escape)
        && owner
            .as_ref()
            .is_some_and(|owner| popup::closes_on_escape(owner, window));
    let escape_policy = pressed
        .then(|| {
            (text == SharedString::from(Key::Escape))
                .then(|| window.on_unhandled_escape())
                .flatten()
        })
        .flatten()
        .filter(|_| owner.is_none());
    if let Some(hook) = escape_policy {
        let accepted = window
            .window()
            .dispatch_event_with_result(WindowEvent::KeyPressed { text });
        if matches!(accepted, Ok(WindowEventDispatchResult::Rejected)) {
            hook();
        }
        return;
    }
    window.window().dispatch_event(if pressed {
        WindowEvent::KeyPressed { text }
    } else {
        WindowEvent::KeyReleased { text }
    });
    if escape && let Some(owner) = owner {
        popup::close(&owner, window);
    }
}

/// Gives `window` a repeat of a held key, through its hook as the press went. Slint gets
/// `KeyPressRepeated`, which a config reads as `event.repeat`; the platform's own Escape handling
/// (closing a popup, the unhandled-Escape hook) acts on the press alone.
fn dispatch_repeat(window: &LayerWindow, text: SharedString) {
    if let Some(hook) = window.input_hook()
        && hook(
            window.window(),
            InputEvent::Key {
                text: &text,
                pressed: true,
                repeat: true,
            },
        )
    {
        return;
    }
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressRepeated { text });
}

impl KeyboardHandler for State {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        surface: &WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.before_slint();
        self.keyboard_surface = Some(surface.clone());
        if self.is_lock_surface(surface) {
            self.lock_keyboard.entered();
            self.set_keyboard_elsewhere(false);
        }
        if let Some(window) = self.window_of(surface) {
            let entered = WindowRef(Rc::downgrade(&window));
            let told = self.focus.enter(entered.clone());
            if told
                .iter()
                .any(|told| matches!(told, Tell::Active(_, true)))
            {
                self.keyboard_entered = Some((entered, false));
            }
            tell(told);
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        surface: &WlSurface,
        _: u32,
    ) {
        self.before_slint();
        self.keyboard_surface = None;
        self.repeat.stop();
        if let Some(window) = self.window_of(surface) {
            self.touch_typing
                .window_left(&WindowRef(Rc::downgrade(&window)));
            self.publish_touch_typing();
        }
        if self.shared.lock.get() == LockState::Locked
            && let Some(lock) = self
                .surfaces
                .iter()
                .find(|other| other.is_lock() && other.is(surface))
        {
            self.lock_keyboard.left(Weak::clone(&lock.window));
        }
        self.focus.leave();
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.before_slint();
        // only the seat's keyboard reaches here: `Keys.send` and the others dispatch into Slint
        // directly
        self.touch_typing.key();
        self.publish_touch_typing();
        self.note_press(serial, self.keyboard_surface.clone());
        self.forward_key(&event, true);
        // a key without text, or one a compose sequence took, leaves the repeat as it is; a
        // modifier's repeat would tell Slint nothing
        let repeats =
            self.repeating_keys.repeats(event.raw_code) && Modifier::of(event.keysym).is_none();
        if let Some(text) = keys::pressed(event.keysym, event.utf8.as_deref()) {
            self.repeat
                .press(event.raw_code, text, repeats, Instant::now());
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.before_slint();
        self.repeat.release(event.raw_code);
        self.forward_key(&event, false);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.before_slint();
        let locks = KeyLocks {
            caps_lock: modifiers.caps_lock,
            num_lock: modifiers.num_lock,
        };
        if platform::replace_locks(&self.shared.locks, locks) {
            self.shared.locks_changed.set(true);
        }
        tell(self.focus.modifiers(modifiers));
        self.share_held_modifiers();
        self.tell_keyboard_entered();
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        // the compositor repeats the key itself
        self.before_slint();
        if let Some(text) = keys::pressed(event.keysym, event.utf8.as_deref()) {
            self.send_repeat(text);
        }
    }

    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        info: RepeatInfo,
    ) {
        self.repeat.set_rate(Rate::of(info));
    }

    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        keymap: Keymap<'_>,
    ) {
        // the held key's code may stand for another key now
        self.repeat.stop();
        self.repeating_keys.learn(keymap.as_string());
    }
}

/// The roundtrip after a keyboard came back to a seat that had none while a lock surface had it.
#[derive(Debug)]
pub(super) struct KeyboardBack;

impl Dispatch<WlCallback, KeyboardBack> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &KeyboardBack,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.lock_keyboard.returned();
        }
    }
}

/// A window as the keyboard focus names it: the same window is the same allocation.
#[derive(Debug, Clone)]
pub(super) struct WindowRef(pub(super) Weak<LayerWindow>);

impl PartialEq for WindowRef {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

pub(super) fn tell(told: Vec<Tell<WindowRef>>) {
    for tell in told {
        match tell {
            Tell::Active(window, active) => {
                if let Some(window) = window.0.upgrade() {
                    window
                        .window()
                        .dispatch_event(WindowEvent::WindowActiveChanged(active));
                    // the hook for `true` waits for the modifiers (`tell_keyboard_entered`)
                    if !active {
                        window.keyboard_changed(false);
                    }
                }
            }
            Tell::Modifiers(window, changes) => {
                let Some(window) = window.0.upgrade() else {
                    continue;
                };
                for (modifier, pressed) in changes {
                    let text = SharedString::from(modifier.key());
                    window.window().dispatch_event(if pressed {
                        WindowEvent::KeyPressed { text }
                    } else {
                        WindowEvent::KeyReleased { text }
                    });
                }
            }
        }
    }
}

impl State {
    /// The window keys go to: the popup opened last over the window with the keyboard, where
    /// Slint moved the focus, or that window itself. sway keeps the keyboard on a layer surface
    /// while its popups are open.
    fn keyboard_target(&self) -> Option<Rc<LayerWindow>> {
        let target = self.focused_window()?;
        (!self.barred_from_keys(&target)).then_some(target)
    }

    /// Whether `window` gets no keys because the session is locked and it isn't a lock window.
    /// The compositor already keeps the keyboard from such a window (`keyboard_while`); this is the
    /// second line, for a key that gets here anyway. Logs the drop without the key.
    fn barred_from_keys(&self, window: &LayerWindow) -> bool {
        let barred = input_barred(self.locking(), window.is_lock_window());
        if barred {
            tracing::debug!(
                "dropping a key: the session is locked and the window isn't a lock window"
            );
        }
        barred
    }

    fn focused_window(&self) -> Option<Rc<LayerWindow>> {
        let focused = self.focus.current()?;
        let Some(mut target) = self
            .surfaces
            .iter()
            .find(|surface| surface.shows(&focused.0))
        else {
            return focused.0.upgrade();
        };
        while let Some(popup) = self
            .surfaces
            .iter()
            .rev()
            .find(|surface| surface.takes_keys_over(target))
        {
            target = popup;
        }
        target.window.upgrade()
    }

    /// Tells the window the keyboard left during the last dispatch, unless it came back, that
    /// its modifiers are up and it's inactive. Called after every dispatch.
    pub(crate) fn settle_keyboard(&mut self) {
        tell(self.focus.settle());
        self.share_held_modifiers();
        // a compositor that sends no modifiers after an `enter` doesn't hold the hook for ever
        match &mut self.keyboard_entered {
            Some((_, waited @ false)) => *waited = true,
            _ => self.tell_keyboard_entered(),
        }
        if let Some(window) = self.lock_keyboard.settle() {
            self.lost_lock_keyboard(&window);
        }
    }

    /// Tells the window the keyboard entered, once the modifiers that follow the `enter` are in
    /// the platform's state, unless the keyboard left it meanwhile.
    fn tell_keyboard_entered(&mut self) {
        let Some((window, _)) = self.keyboard_entered.take() else {
            return;
        };
        if self.focus.current() == Some(&window)
            && let Some(window) = window.0.upgrade()
        {
            // a window's change handlers may run before the loop publishes the modifiers, and a
            // handler for `Surface.keyboard-focused` must see the ones that came with the `enter`
            self.shared.notify_locks();
            window.keyboard_changed(true);
        }
    }

    /// How long until the held key repeats; `None` while none does.
    pub(crate) fn key_repeat_in(&self) -> Option<Duration> {
        self.repeat.due_in(Instant::now())
    }

    /// Repeats the held key when its repeat is due, in the window keys go to now. A repeat that
    /// no window takes ends it: a key held while its window went wakes the loop no more.
    pub(crate) fn repeat_held_key(&mut self) {
        let Some(text) = self.repeat.due(Instant::now()) else {
            return;
        };
        self.before_slint();
        if !self.send_repeat(text) {
            self.repeat.stop();
        }
    }

    /// Gives the window keys go to a repeat of `text`; `false` when no window takes keys.
    fn send_repeat(&self, text: SharedString) -> bool {
        let Some(window) = self.keyboard_target() else {
            return false;
        };
        self.note_lock_activity(&window);
        dispatch_repeat(&window, text);
        true
    }

    /// Publishes the modifiers held while a window of this platform has the keyboard.
    fn share_held_modifiers(&self) {
        let held = self.focus.held();
        if self.shared.modifiers.replace(held) != held {
            self.shared.locks_changed.set(true);
        }
    }

    fn forward_key(&mut self, event: &KeyEvent, pressed: bool) {
        let Some(window) = self.keyboard_target() else {
            return;
        };
        self.note_lock_activity(&window);
        if let Some(modifier) = Modifier::of(event.keysym)
            && !self.focus.modifier_key(modifier, pressed)
        {
            return;
        }
        let text = if pressed {
            keys::pressed(event.keysym, event.utf8.as_deref())
        } else {
            keys::released(event.keysym)
        };
        let Some(text) = text else { return };
        dispatch_key(&window, text, pressed);
    }

    /// Presses and releases `text` with `modifiers` held, for the window with the keyboard or,
    /// with none, for `from`; for nobody when the window with the keyboard is one of `except` or
    /// a popup of one.
    pub(super) fn send_key(
        &self,
        from: &Weak<LayerWindow>,
        except: &[Weak<LayerWindow>],
        text: &str,
        modifiers: KeyModifiers,
        action: KeyAction,
    ) {
        let window = match self.keyboard_target() {
            Some(target) => {
                let owner = target.popup().and_then(window::Popup::owner);
                let excepted = except.iter().filter_map(Weak::upgrade).any(|window| {
                    Rc::ptr_eq(&window, &target)
                        || owner
                            .as_ref()
                            .is_some_and(|owner| Rc::ptr_eq(&window, owner))
                });
                if excepted {
                    return;
                }
                target
            }
            None => match from.upgrade() {
                Some(window) => window,
                None => return,
            },
        };
        if self.barred_from_keys(&window) {
            return;
        }
        for (text, pressed) in action.events(modifiers, text) {
            dispatch_key(&window, text, pressed);
        }
    }
}
