//! Keys into the client that has the keyboard: one `zwp_virtual_keyboard_v1` on the service's own
//! connection, for what the input method can't carry (Backspace where a field sent no text, arrows,
//! Return, Ctrl combinations, text for clients that never enable text input).
//!
//! # Notes
//!
//! - **Same grant as the input method.** Keys go wherever the seat's keyboard focus is, so they
//!   work only while the input method is available; without it, a key is dropped.
//! - **Made on the first key,** not at bind, and destroyed with the input method. Every key and
//!   modifier still held is released first, so nothing stays down in a client.
//! - **The seat's own keymap.** Read from `wl_keyboard.keymap` and uploaded as the device's, so a
//!   client sees the layout it already has. Where the seat has no keyboard, a built-in keymap
//!   with the keys that aren't text stands in. A new keymap from the seat (a layout switch) is
//!   uploaded when it arrives, after the held keys are released.
//! - **Keys are Slint key texts.** One character, or a `Key` value; each becomes the keycode and
//!   shift level the keymap types it with, and the Shift or `AltGr` of that level is held around it.
//! - **Modifiers are keys too.** Holding one sets its bit in the device's modifier state; the
//!   compositor doesn't derive modifiers from the key events of a virtual keyboard.

use std::collections::HashMap;
use std::io::{self, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::fs::FileExt as _;

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use rustix::time::{ClockId, clock_gettime};
use tracing::debug;
use wayland_client::protocol::wl_keyboard::{self, KeymapFormat, WlKeyboard};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use xkbcommon::xkb::{self, ModMask};

use super::Client;
use super::input_method::LiveInputMethod;
use crate::Command;

/// The longest keymap taken from the seat: real ones are about 100 KiB.
const MAX_KEYMAP: u32 = 4 << 20;
/// How many key commands wait for the seat's keymap at the most.
const MAX_QUEUED: usize = 64;
/// The offset between an evdev code and the xkb keycode of the same key.
const EVDEV_OFFSET: u32 = 8;

/// The keys of the built-in keymap: xkb keycodes, which are evdev's plus 8.
const BUILT_IN: &str = r#"xkb_keymap {
    xkb_keycodes "atria-keys" {
        minimum = 8;
        maximum = 255;
        <ESC> = 9;
        <BKSP> = 22;
        <TAB> = 23;
        <RTRN> = 36;
        <SPCE> = 65;
        <HOME> = 110;
        <UP> = 111;
        <PGUP> = 112;
        <LEFT> = 113;
        <RGHT> = 114;
        <END> = 115;
        <DOWN> = 116;
        <PGDN> = 117;
        <INS> = 118;
        <DELE> = 119;
    };
    xkb_types "atria-keys" {
        type "ONE_LEVEL" {
            modifiers = none;
            map[none] = Level1;
            level_name[Level1] = "Any";
        };
    };
    xkb_compat "atria-keys" {
    };
    xkb_symbols "atria-keys" {
        key <ESC> { type = "ONE_LEVEL", symbols[Group1] = [ Escape ] };
        key <BKSP> { type = "ONE_LEVEL", symbols[Group1] = [ BackSpace ] };
        key <TAB> { type = "ONE_LEVEL", symbols[Group1] = [ Tab ] };
        key <RTRN> { type = "ONE_LEVEL", symbols[Group1] = [ Return ] };
        key <SPCE> { type = "ONE_LEVEL", symbols[Group1] = [ space ] };
        key <HOME> { type = "ONE_LEVEL", symbols[Group1] = [ Home ] };
        key <UP> { type = "ONE_LEVEL", symbols[Group1] = [ Up ] };
        key <PGUP> { type = "ONE_LEVEL", symbols[Group1] = [ Prior ] };
        key <LEFT> { type = "ONE_LEVEL", symbols[Group1] = [ Left ] };
        key <RGHT> { type = "ONE_LEVEL", symbols[Group1] = [ Right ] };
        key <END> { type = "ONE_LEVEL", symbols[Group1] = [ End ] };
        key <DOWN> { type = "ONE_LEVEL", symbols[Group1] = [ Down ] };
        key <PGDN> { type = "ONE_LEVEL", symbols[Group1] = [ Next ] };
        key <INS> { type = "ONE_LEVEL", symbols[Group1] = [ Insert ] };
        key <DELE> { type = "ONE_LEVEL", symbols[Group1] = [ Delete ] };
    };
};
"#;

/// What a Slint key text names, besides a character: the `Key` values that are keys or modifiers,
/// by the xkb keysym name each is (the table is `i-slint-common`'s `key_codes`, which this crate
/// doesn't depend on).
const SPECIAL: &[(char, &str)] = &[
    ('\u{8}', "BackSpace"),
    ('\u{9}', "Tab"),
    ('\u{a}', "Return"),
    ('\u{1b}', "Escape"),
    ('\u{19}', "ISO_Left_Tab"),
    ('\u{7f}', "Delete"),
    ('\u{F700}', "Up"),
    ('\u{F701}', "Down"),
    ('\u{F702}', "Left"),
    ('\u{F703}', "Right"),
    ('\u{F727}', "Insert"),
    ('\u{F729}', "Home"),
    ('\u{F72B}', "End"),
    ('\u{F72C}', "Page_Up"),
    ('\u{F72D}', "Page_Down"),
    ('\u{F735}', "Menu"),
];

/// A modifier a config holds down as a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modifier {
    Shift,
    Control,
    Alt,
    AltGr,
    Meta,
}

/// What a key text means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Meaning {
    Modifier(Modifier),
    Keysym(xkb::Keysym),
}

/// What a Slint key text means, `None` for what isn't a key (Caps Lock, an unknown `Key`, text of
/// more than one character).
fn meaning(text: &str) -> Option<Meaning> {
    let mut chars = text.chars();
    let character = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let modifier = |modifier| Some(Meaning::Modifier(modifier));
    match character {
        '\u{10}' | '\u{15}' => return modifier(Modifier::Shift),
        '\u{11}' | '\u{16}' => return modifier(Modifier::Control),
        '\u{12}' => return modifier(Modifier::Alt),
        '\u{13}' => return modifier(Modifier::AltGr),
        '\u{17}' | '\u{18}' => return modifier(Modifier::Meta),
        _ => {}
    }
    if let Some((_, name)) = SPECIAL.iter().find(|(key, _)| *key == character) {
        return keysym_named(name);
    }
    // F1 to F24 are consecutive in Slint's private use area
    if let Some(number) = u32::from(character)
        .checked_sub(0xF704)
        .filter(|number| *number < 24)
    {
        return keysym_named(&format!("F{}", number + 1));
    }
    if character.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&character) {
        return None;
    }
    Some(Meaning::Keysym(xkb::utf32_to_keysym(u32::from(character))))
}

fn keysym_named(name: &str) -> Option<Meaning> {
    let keysym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    (keysym != xkb::Keysym::NoSymbol).then_some(Meaning::Keysym(keysym))
}

/// The bits of the modifiers in a keymap's modifier state; 0 for one the keymap doesn't have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Masks {
    shift: ModMask,
    control: ModMask,
    alt: ModMask,
    level3: ModMask,
    meta: ModMask,
}

impl Masks {
    fn of(keymap: &xkb::Keymap) -> Self {
        let mask = |name: &str| {
            let index = keymap.mod_get_index(name);
            if index == xkb::MOD_INVALID {
                0
            } else {
                1u32.checked_shl(index).unwrap_or(0)
            }
        };
        Self {
            shift: mask(xkb::MOD_NAME_SHIFT),
            control: mask(xkb::MOD_NAME_CTRL),
            alt: mask(xkb::MOD_NAME_ALT),
            level3: mask(xkb::MOD_NAME_ISO_LEVEL3_SHIFT),
            meta: mask(xkb::MOD_NAME_LOGO),
        }
    }

    fn of_modifier(self, modifier: Modifier) -> ModMask {
        match modifier {
            Modifier::Shift => self.shift,
            Modifier::Control => self.control,
            Modifier::Alt => self.alt,
            Modifier::AltGr => self.level3,
            Modifier::Meta => self.meta,
        }
    }
}

/// The key that types a keysym, and the modifiers its level needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stroke {
    /// The evdev code, which is what the virtual keyboard's `key` takes.
    code: u32,
    modifiers: ModMask,
}

/// A keymap, reduced to what the service looks up: which key types each keysym. It holds no xkb
/// objects, which aren't `Send`.
#[derive(Debug, Clone, Default)]
pub(super) struct Layout {
    /// The keymap as the compositor gets it.
    text: String,
    /// The keymap compiled and written out again: two texts of one keymap are equal in this form.
    normal: String,
    masks: Masks,
    strokes: HashMap<u32, Stroke>,
}

impl Layout {
    /// The keymap in `text`, `None` when it doesn't compile.
    pub(super) fn compile(text: &str) -> Option<Self> {
        // the xkbcommon binding panics on a NUL
        let text = text.split('\0').next().unwrap_or_default();
        let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            text.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )?;
        let masks = Masks::of(&keymap);
        let mut strokes = HashMap::new();
        let mut state = xkb::State::new(&keymap);
        // the plainest way to type a keysym wins: no modifier, then Shift, AltGr, both
        for modifiers in [0, masks.shift, masks.level3, masks.shift | masks.level3] {
            state.update_mask(modifiers, 0, 0, 0, 0, 0);
            for raw in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
                let Some(code) = raw.checked_sub(EVDEV_OFFSET) else {
                    continue;
                };
                for keysym in state.key_get_syms(xkb::Keycode::new(raw)) {
                    strokes
                        .entry(keysym.raw())
                        .or_insert(Stroke { code, modifiers });
                }
            }
        }
        Some(Self {
            normal: keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1),
            text: text.to_owned(),
            masks,
            strokes,
        })
    }

    /// The built-in keymap: the keys that aren't text, and Space.
    fn built_in() -> Self {
        // the text is fixed and tested to compile
        Self::compile(BUILT_IN).unwrap_or_default()
    }

    fn stroke(&self, keysym: xkb::Keysym) -> Option<Stroke> {
        self.strokes.get(&keysym.raw()).copied()
    }
}

/// What a key command asks of the device, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Request {
    /// The device's modifier state.
    Modifiers(ModMask),
    Key {
        /// The evdev code.
        code: u32,
        down: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldKey {
    text: String,
    code: u32,
    /// What its level needs beyond the modifiers held on their own.
    modifiers: ModMask,
}

/// The keys and modifiers held down, and what the device was last told of them.
#[derive(Debug, Default)]
pub(super) struct Held {
    modifiers: Vec<(String, Modifier)>,
    keys: Vec<HeldKey>,
    sent: ModMask,
}

impl Held {
    /// The requests that press `text`: none for a key that is held already or that `layout`
    /// can't type.
    pub(super) fn press(&mut self, layout: &Layout, text: &str) -> Vec<Request> {
        let held = |text: &str| {
            self.modifiers.iter().any(|(held, _)| held == text)
                || self.keys.iter().any(|key| key.text == text)
        };
        if held(text) {
            return Vec::new();
        }
        let mut requests = Vec::new();
        match meaning(text) {
            None => debug!("not a key: nothing was pressed"),
            Some(Meaning::Modifier(modifier)) => {
                self.modifiers.push((text.to_owned(), modifier));
                self.update_modifiers(layout, &mut requests);
            }
            Some(Meaning::Keysym(keysym)) => {
                let Some(stroke) = layout.stroke(keysym) else {
                    debug!("the keymap can't type this key: nothing was pressed");
                    return requests;
                };
                self.keys.push(HeldKey {
                    text: text.to_owned(),
                    code: stroke.code,
                    modifiers: stroke.modifiers,
                });
                self.update_modifiers(layout, &mut requests);
                requests.push(Request::Key {
                    code: stroke.code,
                    down: true,
                });
            }
        }
        requests
    }

    /// The requests that release `text`: none for a key that isn't held.
    pub(super) fn release(&mut self, layout: &Layout, text: &str) -> Vec<Request> {
        let mut requests = Vec::new();
        if let Some(at) = self.keys.iter().position(|key| key.text == text) {
            let key = self.keys.remove(at);
            requests.push(Request::Key {
                code: key.code,
                down: false,
            });
        } else if let Some(at) = self.modifiers.iter().position(|(held, _)| held == text) {
            self.modifiers.remove(at);
        } else {
            return requests;
        }
        self.update_modifiers(layout, &mut requests);
        requests
    }

    /// The requests that let go of everything held, the latest first.
    pub(super) fn release_all(&mut self, layout: &Layout) -> Vec<Request> {
        let mut requests: Vec<_> = self
            .keys
            .drain(..)
            .rev()
            .map(|key| Request::Key {
                code: key.code,
                down: false,
            })
            .collect();
        self.modifiers.clear();
        self.update_modifiers(layout, &mut requests);
        requests
    }

    fn update_modifiers(&mut self, layout: &Layout, requests: &mut Vec<Request>) {
        let held = self.modifiers.iter().fold(0, |mask, (_, modifier)| {
            mask | layout.masks.of_modifier(*modifier)
        });
        let wanted = self
            .keys
            .iter()
            .fold(held, |mask, key| mask | key.modifiers);
        if wanted != self.sent {
            self.sent = wanted;
            requests.push(Request::Modifiers(wanted));
        }
    }
}

/// The virtual keyboard and what is held on it.
#[derive(Debug)]
pub(super) struct Live {
    device: ZwpVirtualKeyboardV1,
    layout: Layout,
    held: Held,
}

impl Live {
    fn send(&self, requests: &[Request]) {
        let time = time();
        for request in requests {
            match *request {
                Request::Modifiers(mask) => self.device.modifiers(mask, 0, 0, 0),
                Request::Key { code, down } => self.device.key(time, code, u32::from(down)),
            }
        }
    }

    fn upload(&self) {
        match keymap_file(&self.layout.text) {
            Ok((file, size)) => self
                .device
                .keymap(KeymapFormat::XkbV1.into(), file.as_fd(), size),
            Err(error) => debug!(%error, "the keymap could not be handed over"),
        }
    }
}

/// What the service keeps for keys.
#[derive(Debug, Default)]
pub(super) struct Keys {
    /// Bound once: version 1 has no request that destroys it.
    manager: Option<ZwpVirtualKeyboardManagerV1>,
    /// The seat's keyboard, made when the first key needs its keymap and kept for the connection:
    /// a seat bound below version 3 has no way to release it.
    seat_keyboard: Option<WlKeyboard>,
    /// The keymap the seat last announced.
    seat_keymap: Option<String>,
    live: Option<Live>,
    /// Keys that came before the seat's keymap did.
    queued: Vec<Command>,
}

impl Client {
    /// Presses or releases the key of `command`, or queues it until the seat's keymap is known.
    pub(super) fn key_command(&mut self, command: &Command) {
        let usable = self
            .input_method
            .as_ref()
            .is_some_and(LiveInputMethod::is_available);
        if !usable {
            debug!("the input method isn't available: no key was sent");
            return;
        }
        if self.keys.live.is_none() && !self.start_keys(command) {
            return;
        }
        let Some(live) = &mut self.keys.live else {
            return;
        };
        let requests = match command {
            Command::PressKey(text) => live.held.press(&live.layout, &text.0),
            Command::ReleaseKey(text) => live.held.release(&live.layout, &text.0),
            _ => return,
        };
        live.send(&requests);
    }

    /// Makes the virtual keyboard; `false` when it isn't there yet. A command that has to wait for
    /// the seat's keymap is queued.
    fn start_keys(&mut self, command: &Command) -> bool {
        if self.keys.manager.is_none() {
            self.keys.manager = self
                .globals
                .bind::<ZwpVirtualKeyboardManagerV1, _, _>(&self.qh, 1..=1, ())
                .ok();
        }
        let (Some(manager), Some(seat)) = (self.keys.manager.clone(), self.seat.clone()) else {
            debug!("the compositor has no virtual keyboard: no key was sent");
            return false;
        };
        if self.seat_has_keyboard && self.keys.seat_keymap.is_none() {
            if self.keys.seat_keyboard.is_none() {
                self.keys.seat_keyboard = Some(seat.get_keyboard(&self.qh, ()));
            }
            if self.keys.queued.len() < MAX_QUEUED {
                self.keys.queued.push(command.clone());
            }
            return false;
        }
        let layout = self
            .keys
            .seat_keymap
            .as_deref()
            .and_then(Layout::compile)
            .unwrap_or_else(Layout::built_in);
        let device = manager.create_virtual_keyboard(&seat, &self.qh, ());
        let live = Live {
            device,
            layout,
            held: Held::default(),
        };
        live.upload();
        self.keys.live = Some(live);
        true
    }

    /// Lets go of every key and destroys the virtual keyboard.
    pub(super) fn stop_keys(&mut self) {
        self.keys.queued.clear();
        if let Some(mut live) = self.keys.live.take() {
            let requests = live.held.release_all(&live.layout);
            live.send(&requests);
            live.device.destroy();
        }
    }

    /// The seat announced a keymap: kept for the next device, and taken up by the one made.
    fn seat_keymap_changed(&mut self, text: String) {
        let layout = Layout::compile(&text);
        self.keys.seat_keymap = Some(text);
        if let Some(live) = &mut self.keys.live {
            // the compositor tells the keymap of a device that typed to everyone, ours included
            if let Some(layout) = layout.filter(|layout| layout.normal != live.layout.normal) {
                debug!("the seat's keymap changed: uploading it");
                let requests = live.held.release_all(&live.layout);
                live.send(&requests);
                live.layout = layout;
                live.upload();
            }
            return;
        }
        for command in std::mem::take(&mut self.keys.queued) {
            self.key_command(&command);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Client {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.events.virtual_keys.count();
        if let wl_keyboard::Event::Keymap {
            format: WEnum::Value(KeymapFormat::XkbV1),
            fd,
            size,
        } = event
        {
            match read_keymap(fd, size) {
                Ok(text) => state.seat_keymap_changed(text),
                Err(error) => debug!(%error, "the seat's keymap could not be read"),
            }
        }
    }
}

wayland_client::delegate_noop!(Client: ignore ZwpVirtualKeyboardManagerV1);
wayland_client::delegate_noop!(Client: ignore ZwpVirtualKeyboardV1);

/// An event timestamp: milliseconds of the monotonic clock, as the compositor's own input events
/// have them, wrapped to 32 bits.
fn time() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);
    let millis = now
        .tv_sec
        .wrapping_mul(1000)
        .wrapping_add(now.tv_nsec / 1_000_000);
    u32::try_from(millis & i64::from(u32::MAX)).unwrap_or_default()
}

/// The keymap in a sealed memfd, NUL-terminated because the compositor reads it as a C string, and
/// its size with the NUL.
fn keymap_file(text: &str) -> io::Result<(OwnedFd, u32)> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let size = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    let mut file = std::fs::File::from(memfd_create(
        "atria-keys-keymap",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?);
    file.write_all(&bytes)?;
    fcntl_add_seals(
        &file,
        SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE | SealFlags::SEAL,
    )?;
    Ok((file.into(), size))
}

/// The text of the keymap the seat sent: `size` bytes of `fd`, up to the NUL.
fn read_keymap(fd: OwnedFd, size: u32) -> io::Result<String> {
    if size > MAX_KEYMAP {
        return Err(io::Error::other("the keymap is too large"));
    }
    // the descriptor's offset is wherever the compositor left it after writing the file
    let mut bytes = vec![0; usize::try_from(size).unwrap_or_default()];
    std::fs::File::from(fd).read_exact_at(&mut bytes, 0)?;
    let text = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    String::from_utf8(text.to_vec()).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(names: &str) -> Layout {
        let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            names,
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the layout compiles");
        Layout::compile(&keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).expect("it compiles")
    }

    const KEY_A: u32 = 30;
    const KEY_B: u32 = 48;
    const KEY_BACKSPACE: u32 = 14;
    const KEY_LEFT: u32 = 105;
    const KEY_LEFTCTRL_MASK: ModMask = 1 << 2;
    const SHIFT: ModMask = 1;

    fn key(code: u32, down: bool) -> Request {
        Request::Key { code, down }
    }

    #[test]
    fn the_built_in_keymap_compiles_and_types_the_keys_that_arent_text() {
        let layout = Layout::built_in();
        assert!(!layout.text.is_empty(), "the built-in keymap compiles");
        for (text, code) in [
            ("\u{8}", KEY_BACKSPACE),
            ("\u{F702}", KEY_LEFT),
            ("\n", 28),
            ("\t", 15),
            ("\u{1b}", 1),
            (" ", 57),
        ] {
            let Some(Meaning::Keysym(keysym)) = meaning(text) else {
                panic!("{text:?} is a key");
            };
            assert_eq!(
                layout.stroke(keysym),
                Some(Stroke { code, modifiers: 0 }),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_character_is_found_with_the_level_it_needs() {
        let us = layout("us");
        let stroke = |text: &str| match meaning(text) {
            Some(Meaning::Keysym(keysym)) => us.stroke(keysym),
            other => panic!("{text:?} is {other:?}"),
        };
        assert_eq!(
            stroke("a"),
            Some(Stroke {
                code: KEY_A,
                modifiers: 0
            })
        );
        assert_eq!(
            stroke("B"),
            Some(Stroke {
                code: KEY_B,
                modifiers: SHIFT
            })
        );
        // Shift+Tab is how the keymap types Backtab
        assert_eq!(
            stroke("\u{19}"),
            Some(Stroke {
                code: 15,
                modifiers: SHIFT
            })
        );
    }

    #[test]
    fn the_german_layout_types_umlauts_plainly_and_the_at_sign_with_altgr() {
        let de = layout("de");
        let at = |text: &str| match meaning(text) {
            Some(Meaning::Keysym(keysym)) => de.stroke(keysym),
            other => panic!("{text:?} is {other:?}"),
        };
        assert_eq!(at("ä").map(|stroke| stroke.modifiers), Some(0));
        assert_eq!(at("Ä").map(|stroke| stroke.modifiers), Some(de.masks.shift));
        assert_eq!(
            at("@"),
            Some(Stroke {
                code: 16,
                modifiers: de.masks.level3
            })
        );
        assert_ne!(de.masks.level3, 0, "the layout has AltGr");
    }

    #[test]
    fn slint_key_texts_mean_keys_and_modifiers() {
        assert_eq!(meaning("\u{F700}"), Some(Meaning::Keysym(xkb::Keysym::Up)));
        assert_eq!(meaning("\u{F70B}"), Some(Meaning::Keysym(xkb::Keysym::F8)));
        assert_eq!(
            meaning("\u{16}"),
            Some(Meaning::Modifier(Modifier::Control))
        );
        assert_eq!(meaning("\u{13}"), Some(Meaning::Modifier(Modifier::AltGr)));
        assert_eq!(meaning("\u{14}"), None, "Caps Lock is not a key to hold");
        assert_eq!(meaning("\u{F8F0}"), None, "an unknown Key");
        assert_eq!(meaning("ab"), None);
        assert_eq!(meaning(""), None);
    }

    #[test]
    fn a_plain_key_goes_down_and_up_with_no_modifier_state() {
        let us = layout("us");
        let mut held = Held::default();
        assert_eq!(held.press(&us, "a"), [key(KEY_A, true)]);
        assert_eq!(held.press(&us, "a"), [], "a key held is not pressed again");
        assert_eq!(held.release(&us, "a"), [key(KEY_A, false)]);
        assert_eq!(held.release(&us, "a"), [], "nothing to release");
    }

    #[test]
    fn a_character_of_the_second_level_holds_shift_around_its_key() {
        let us = layout("us");
        let mut held = Held::default();
        assert_eq!(
            held.press(&us, "B"),
            [Request::Modifiers(SHIFT), key(KEY_B, true)]
        );
        assert_eq!(
            held.release(&us, "B"),
            [key(KEY_B, false), Request::Modifiers(0)]
        );
    }

    #[test]
    fn a_modifier_that_is_held_already_is_not_added_for_a_level() {
        let us = layout("us");
        let mut held = Held::default();
        assert_eq!(
            held.press(&us, "\u{10}"),
            [Request::Modifiers(SHIFT)],
            "Shift is held"
        );
        assert_eq!(
            held.press(&us, "B"),
            [key(KEY_B, true)],
            "no second modifier request"
        );
        assert_eq!(held.release(&us, "B"), [key(KEY_B, false)]);
        assert_eq!(held.release(&us, "\u{10}"), [Request::Modifiers(0)]);
    }

    #[test]
    fn held_modifiers_are_the_device_modifier_state() {
        let us = layout("us");
        let mut held = Held::default();
        assert_eq!(
            held.press(&us, "\u{11}"),
            [Request::Modifiers(KEY_LEFTCTRL_MASK)]
        );
        assert_eq!(
            held.press(&us, "\u{F702}"),
            [key(KEY_LEFT, true)],
            "Ctrl+Left"
        );
        assert_eq!(
            held.press(&us, "\u{10}"),
            [Request::Modifiers(KEY_LEFTCTRL_MASK | SHIFT)]
        );
        assert_eq!(held.release(&us, "\u{11}"), [Request::Modifiers(SHIFT)]);
    }

    #[test]
    fn what_the_keymap_cant_type_is_ignored() {
        let builtin = Layout::built_in();
        let mut held = Held::default();
        assert_eq!(held.press(&builtin, "ä"), []);
        assert_eq!(held.press(&builtin, "\u{14}"), []);
        assert_eq!(held.press(&builtin, "\u{F8F0}"), []);
    }

    #[test]
    fn everything_held_is_released_at_the_end_the_latest_first() {
        let us = layout("us");
        let mut held = Held::default();
        drop(held.press(&us, "\u{11}"));
        drop(held.press(&us, "a"));
        drop(held.press(&us, "B"));
        assert_eq!(
            held.release_all(&us),
            [key(KEY_B, false), key(KEY_A, false), Request::Modifiers(0)]
        );
        assert_eq!(held.release_all(&us), [], "nothing is left");
    }

    #[test]
    fn the_keymap_file_is_sealed_and_ends_in_a_nul() {
        use std::io::Seek as _;

        let (file, size) = keymap_file("abc").unwrap();
        assert_eq!(size, 4);
        let seals = rustix::fs::fcntl_get_seals(&file).unwrap();
        assert!(seals.contains(SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW));
        let mut file = std::fs::File::from(file);
        file.rewind().unwrap();
        assert_eq!(read_keymap(file.into(), 4).unwrap(), "abc");
    }

    #[test]
    fn two_texts_of_one_keymap_compare_equal_and_a_layout_switch_does_not() {
        let us = layout("us");
        let again = Layout::compile(&us.normal).expect("it compiles again");
        assert_eq!(us.normal, again.normal);
        assert_ne!(us.normal, layout("de").normal);
    }
}
