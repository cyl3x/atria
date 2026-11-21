//! The keymap the virtual keyboard uploads, the keys that keysym names and characters stand for,
//! and the modifier state the virtual keyboard reports. Sending the requests is the devices
//! module's job.

use xkbcommon::xkb;

use crate::Error;

/// xkb keycodes are evdev codes plus this offset; the compositor takes evdev codes.
const EVDEV_OFFSET: u32 = 8;

/// The modifier state as `zwp_virtual_keyboard_v1.modifiers` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Modifiers {
    pub(crate) depressed: u32,
    pub(crate) latched: u32,
    pub(crate) locked: u32,
    pub(crate) group: u32,
}

pub(crate) struct Keyboard {
    keymap: xkb::Keymap,
    state: xkb::State,
}

impl Keyboard {
    /// The us layout with the default rules and model.
    pub(crate) fn us() -> Result<Self, Error> {
        Self::with_layouts("us")
    }

    /// The layouts the session's compositor is configured with, `us` unless the session says
    /// otherwise (`ATRIA_TEST_KEYBOARD_LAYOUTS`, `us,de`): a compositor keeps the keymap the
    /// keyboard uploads, so a switch between layouts needs the second one in it. Keys are always
    /// those of the first layout.
    pub(crate) fn from_session() -> Result<Self, Error> {
        let layouts = std::env::var("ATRIA_TEST_KEYBOARD_LAYOUTS").unwrap_or_default();
        Self::with_layouts(if layouts.is_empty() { "us" } else { &layouts })
    }

    fn with_layouts(layouts: &str) -> Result<Self, Error> {
        // XKB_DEFAULT_* from the environment must not change what a key step sends
        let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            layouts,
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or(Error::Keymap)?;
        let state = xkb::State::new(&keymap);
        Ok(Self { keymap, state })
    }

    /// The keymap in the text format, as the compositor reads it.
    pub(crate) fn keymap_text(&self) -> String {
        self.keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
    }

    /// The lowest key that produces the keysym `name` without modifiers.
    pub(crate) fn keycode(&self, name: &str) -> Result<xkb::Keycode, Error> {
        let keysym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
        if keysym == xkb::Keysym::NoSymbol {
            return Err(Error::UnknownKeysym {
                name: name.to_owned(),
            });
        }
        self.key_at_level(keysym, 0).ok_or_else(|| Error::NoKey {
            name: name.to_owned(),
        })
    }

    /// The key that types `character` and whether Shift has to be held with it: `a` is a key,
    /// `A` is Shift and the same key, `*` is Shift and the key of `8`.
    pub(crate) fn key_for_character(&self, character: char) -> Result<(xkb::Keycode, bool), Error> {
        let keysym = xkb::utf32_to_keysym(u32::from(character));
        if keysym == xkb::Keysym::NoSymbol {
            return Err(Error::NoKeyForCharacter { character });
        }
        // the lowest key of either level: the keypad's `(` key would else beat Shift and `9`
        self.keys()
            .find_map(|key| {
                [(0, false), (1, true)]
                    .into_iter()
                    .find_map(|(level, shift)| {
                        self.produces(key, keysym, level).then_some((key, shift))
                    })
            })
            .ok_or(Error::NoKeyForCharacter { character })
    }

    /// The lowest key that produces `keysym` on its `level` in the first layout; level 1 is the
    /// one Shift selects on the us layout.
    fn key_at_level(&self, keysym: xkb::Keysym, level: u32) -> Option<xkb::Keycode> {
        self.keys().find(|&key| self.produces(key, keysym, level))
    }

    fn produces(&self, key: xkb::Keycode, keysym: xkb::Keysym, level: u32) -> bool {
        self.keymap
            .key_get_syms_by_level(key, 0, level)
            .contains(&keysym)
    }

    /// The keymap's keys the compositor can take, lowest first.
    fn keys(&self) -> impl Iterator<Item = xkb::Keycode> {
        let first = self.keymap.min_keycode().raw().max(EVDEV_OFFSET);
        (first..=self.keymap.max_keycode().raw()).map(xkb::Keycode::new)
    }

    /// Records a key event and returns the modifier state to report after it.
    pub(crate) fn update(&mut self, key: xkb::Keycode, direction: xkb::KeyDirection) -> Modifiers {
        self.state.update_key(key, direction);
        Modifiers {
            depressed: self.state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            latched: self.state.serialize_mods(xkb::STATE_MODS_LATCHED),
            locked: self.state.serialize_mods(xkb::STATE_MODS_LOCKED),
            group: self.state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        }
    }
}

/// The keysym name of a modifier as a chord spells it (`Super`, `Ctrl`), or `name` itself for
/// anything else, which is then a keysym name.
pub(crate) fn chord_key_name(name: &str) -> &str {
    match name {
        "Shift" => "Shift_L",
        "Ctrl" | "Control" => "Control_L",
        "Alt" => "Alt_L",
        "Super" | "Logo" => "Super_L",
        other => other,
    }
}

/// The evdev code of a key from [`Keyboard::keycode`], which never returns one below the offset.
pub(crate) fn evdev(key: xkb::Keycode) -> u32 {
    key.raw().saturating_sub(EVDEV_OFFSET)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_layout_is_in_the_keymap_and_the_keys_stay_the_first_ones() {
        let two = Keyboard::with_layouts("us,de").unwrap();
        assert_eq!(two.keymap.num_layouts(), 2);
        assert_eq!(Keyboard::us().unwrap().keymap.num_layouts(), 1);
        let one = Keyboard::us().unwrap();
        for name in ["a", "y", "z", "Return"] {
            assert_eq!(
                two.keycode(name).unwrap(),
                one.keycode(name).unwrap(),
                "{name}"
            );
        }
    }

    #[test]
    fn finds_keys_of_the_us_layout() {
        let keyboard = Keyboard::us().unwrap();
        let evdev_of = |name| evdev(keyboard.keycode(name).unwrap());
        // linux/input-event-codes.h: KEY_A, KEY_ENTER, KEY_ESC, KEY_TAB, KEY_LEFTALT, KEY_LEFTSHIFT
        assert_eq!(evdev_of("a"), 30);
        assert_eq!(evdev_of("Return"), 28);
        assert_eq!(evdev_of("Escape"), 1);
        assert_eq!(evdev_of("Tab"), 15);
        assert_eq!(evdev_of("Alt_L"), 56);
        assert_eq!(evdev_of("Shift_L"), 42);
        assert!(matches!(
            keyboard.keycode("Alt_X"),
            Err(Error::UnknownKeysym { .. })
        ));
        // on the us layout, A needs Shift
        assert!(matches!(keyboard.keycode("A"), Err(Error::NoKey { .. })));
    }

    #[test]
    fn characters_map_to_keys_with_shift_where_needed() {
        let keyboard = Keyboard::us().unwrap();
        let typed = |character| {
            let (key, shift) = keyboard.key_for_character(character).unwrap();
            (evdev(key), shift)
        };
        // linux/input-event-codes.h: KEY_A 30, KEY_1 2, KEY_8 9, KEY_0 11, KEY_EQUAL 13, KEY_SPACE 57
        assert_eq!(typed('a'), (30, false));
        assert_eq!(typed('A'), (30, true));
        assert_eq!(typed('8'), (9, false));
        assert_eq!(typed('*'), (9, true));
        assert_eq!(typed('='), (13, false));
        assert_eq!(typed('+'), (13, true));
        assert_eq!(typed(' '), (57, false));
        assert_eq!(typed('('), (10, true));
        assert!(matches!(
            keyboard.key_for_character('é'),
            Err(Error::NoKeyForCharacter { character: 'é' })
        ));
    }

    #[test]
    fn chords_spell_modifiers_by_their_common_names() {
        let keyboard = Keyboard::us().unwrap();
        for (spelled, evdev_code) in [
            ("Shift", 42),
            ("Ctrl", 29),
            ("Alt", 56),
            ("Super", 125),
            ("space", 57),
        ] {
            let key = keyboard.keycode(chord_key_name(spelled)).unwrap();
            assert_eq!(evdev(key), evdev_code, "{spelled}");
        }
    }

    #[test]
    fn reports_a_held_alt_as_mod1() {
        let mut keyboard = Keyboard::us().unwrap();
        let alt = keyboard.keycode("Alt_L").unwrap();
        let mod1 = 1 << keyboard.keymap.mod_get_index("Mod1");
        assert_eq!(
            keyboard.update(alt, xkb::KeyDirection::Down).depressed,
            mod1
        );
        let a = keyboard.keycode("a").unwrap();
        assert_eq!(keyboard.update(a, xkb::KeyDirection::Down).depressed, mod1);
        assert_eq!(keyboard.update(a, xkb::KeyDirection::Up).depressed, mod1);
        assert_eq!(keyboard.update(alt, xkb::KeyDirection::Up).depressed, 0);
    }

    #[test]
    fn the_keymap_text_is_a_keymap() {
        assert!(
            Keyboard::us()
                .unwrap()
                .keymap_text()
                .starts_with("xkb_keymap {")
        );
    }
}
