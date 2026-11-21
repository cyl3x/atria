//! The keyboard layouts of `j/devices`. Hyprland reports a keyboard's layouts as the codes of its
//! `kb_layout` (`us,de`), with their variants beside them, and the active one only by the
//! description xkb gives it (`active_keymap`: `German`), never by index, and the `activelayout`
//! event carries the same description. The index is learned: a description is bound to the slot it
//! was seen in.

use atria_compositor::KeyboardLayout;
use atria_compositor::xkb::Registry;

use crate::reply::{DevicesReply, KeyboardReply};

/// The layouts of the keyboard the state shows, and what is known of which one is active.
#[derive(Debug, Default)]
pub(crate) struct Keyboards {
    /// The layouts, in the order of `kb_layout`; the id is the code, with its variant in
    /// parentheses (`de(nodeadkeys)`).
    layouts: Vec<KeyboardLayout>,
    /// The description xkb gave the layout at each index, once seen.
    described: Vec<Option<String>>,
    /// The index the config asked a switch to: the next unknown description is its layout.
    switching: Option<usize>,
}

impl Keyboards {
    /// Notes that every keyboard was asked to switch to the layout at `index`.
    pub(crate) fn switching_to(&mut self, index: usize) {
        self.switching = Some(index);
    }

    /// The layouts and the active index of `devices`' keyboard: the one Hyprland calls main, else
    /// the first with layouts, named through `registry`. The index is `None` while the description
    /// of the active layout can't be told from the others'.
    pub(crate) fn read(
        &mut self,
        devices: &DevicesReply,
        registry: &Registry,
    ) -> (Vec<KeyboardLayout>, Option<usize>) {
        let Some(keyboard) = chosen(devices) else {
            *self = Self::default();
            return (Vec::new(), None);
        };
        let layouts = layouts(keyboard, registry);
        if layouts != self.layouts {
            self.described = vec![None; layouts.len()];
            self.switching = None;
            self.layouts = layouts;
        }
        let active = self.locate(&keyboard.active_keymap);
        (self.layouts.clone(), active)
    }

    fn locate(&mut self, description: &str) -> Option<usize> {
        if description.is_empty() {
            return None;
        }
        if let Some(index) = self
            .described
            .iter()
            .position(|known| known.as_deref() == Some(description))
        {
            self.switching = None;
            return Some(index);
        }
        let slot = self.named(description).or_else(|| self.new_slot());
        if let Some(slot) = slot.and_then(|slot| self.described.get_mut(slot)) {
            *slot = Some(description.to_owned());
        }
        self.switching = None;
        slot
    }

    /// The index of the one layout whose registry name is `description`: xkb's description of a
    /// layout is the registry's, so a restart on a layout other than the first knows it at once.
    /// `None` for no such layout or several (the same layout twice, with variants it can't tell).
    fn named(&self, description: &str) -> Option<usize> {
        let mut named = self
            .layouts
            .iter()
            .enumerate()
            .filter(|(_, layout)| layout.name == description);
        match (named.next(), named.next()) {
            (Some((index, _)), None) => Some(index),
            _ => None,
        }
    }

    /// The index an unknown description belongs to: the one a switch asked for, the first when
    /// nothing is known yet (a keyboard starts on its first layout), or the only one left.
    fn new_slot(&self) -> Option<usize> {
        let free = |index: &usize| self.described.get(*index).is_some_and(Option::is_none);
        if let Some(asked) = self.switching.filter(free) {
            return Some(asked);
        }
        if self.described.iter().all(Option::is_none) {
            return Some(0).filter(free);
        }
        let mut unknown = (0..self.described.len()).filter(free);
        match (unknown.next(), unknown.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    }
}

/// The keyboard to show: the main one when it has layouts, else the first that has.
fn chosen(devices: &DevicesReply) -> Option<&KeyboardReply> {
    let with_layouts = || {
        devices
            .keyboards
            .iter()
            .filter(|keyboard| codes(&keyboard.layout).any(|code| !code.is_empty()))
    };
    with_layouts()
        .find(|keyboard| keyboard.main)
        .or_else(|| with_layouts().next())
}

fn codes(list: &str) -> impl Iterator<Item = &str> {
    list.split(',').map(str::trim)
}

fn layouts(keyboard: &KeyboardReply, registry: &Registry) -> Vec<KeyboardLayout> {
    let mut variants = codes(&keyboard.variant);
    codes(&keyboard.layout)
        .zip(std::iter::from_fn(|| Some(variants.next().unwrap_or(""))))
        .filter(|(code, _)| !code.is_empty())
        .map(|(code, variant)| {
            if variant.is_empty() {
                registry.from_id(code)
            } else {
                registry.from_id(&format!("{code}({variant})"))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard(layout: &str, active: &str, main: bool) -> KeyboardReply {
        KeyboardReply {
            layout: layout.into(),
            variant: String::new(),
            active_keymap: active.into(),
            main,
        }
    }

    fn devices(keyboards: Vec<KeyboardReply>) -> DevicesReply {
        DevicesReply { keyboards }
    }

    fn names(codes: &[&str]) -> Vec<KeyboardLayout> {
        codes
            .iter()
            .map(|code| Registry::default().from_id(code))
            .collect()
    }

    fn scan(
        keyboards: &mut Keyboards,
        devices: &DevicesReply,
    ) -> (Vec<KeyboardLayout>, Option<usize>) {
        keyboards.read(devices, &Registry::default())
    }

    #[test]
    fn the_first_description_seen_belongs_to_the_first_layout() {
        let mut keyboards = Keyboards::default();
        let read = scan(
            &mut keyboards,
            &devices(vec![keyboard("us,de", "English (US)", true)]),
        );
        assert_eq!(read, (names(&["us", "de"]), Some(0)));
    }

    #[test]
    fn with_two_layouts_the_other_description_is_the_other_layout() {
        let mut keyboards = Keyboards::default();
        scan(
            &mut keyboards,
            &devices(vec![keyboard("us,de", "English (US)", true)]),
        );
        let read = scan(
            &mut keyboards,
            &devices(vec![keyboard("us,de", "German", true)]),
        );
        assert_eq!(read.1, Some(1));
        let read = scan(
            &mut keyboards,
            &devices(vec![keyboard("us,de", "English (US)", true)]),
        );
        assert_eq!(read.1, Some(0));
    }

    #[test]
    fn with_three_layouts_a_switch_the_config_asked_for_binds_its_description() {
        let mut keyboards = Keyboards::default();
        let read = |keyboards: &mut Keyboards, active| {
            scan(
                keyboards,
                &devices(vec![keyboard("us,de,fr", active, true)]),
            )
        };
        assert_eq!(read(&mut keyboards, "English (US)").1, Some(0));
        // no switch was asked for: two layouts are unknown, so which one this is isn't
        assert_eq!(read(&mut keyboards, "French").1, None);
        keyboards.switching_to(1);
        assert_eq!(read(&mut keyboards, "German").1, Some(1));
        // learned: the earlier unknown one is now the only one left
        assert_eq!(read(&mut keyboards, "French").1, Some(2));
    }

    #[test]
    fn a_change_of_layouts_forgets_what_was_learned() {
        let mut keyboards = Keyboards::default();
        scan(
            &mut keyboards,
            &devices(vec![keyboard("us,de", "English (US)", true)]),
        );
        scan(
            &mut keyboards,
            &devices(vec![keyboard("us,de", "German", true)]),
        );
        let read = scan(
            &mut keyboards,
            &devices(vec![keyboard("de,us", "English (US)", true)]),
        );
        assert_eq!(read, (names(&["de", "us"]), Some(0)));
    }

    #[test]
    fn the_main_keyboard_wins_and_else_the_first_with_layouts() {
        let mut keyboards = Keyboards::default();
        let read = scan(
            &mut keyboards,
            &devices(vec![
                keyboard("us", "English (US)", false),
                keyboard("us,de", "English (US)", true),
            ]),
        );
        assert_eq!(read.0, names(&["us", "de"]));
        let read = scan(
            &mut keyboards,
            &devices(vec![
                keyboard("", "", false),
                keyboard("us,fr", "English (US)", false),
                keyboard("us,de", "English (US)", false),
            ]),
        );
        assert_eq!(read.0, names(&["us", "fr"]));
    }

    #[test]
    fn no_keyboard_means_no_layouts_and_an_empty_description_no_active_one() {
        let mut keyboards = Keyboards::default();
        assert_eq!(scan(&mut keyboards, &devices(vec![])), (Vec::new(), None));
        let read = scan(&mut keyboards, &devices(vec![keyboard("us,de", "", true)]));
        assert_eq!(read, (names(&["us", "de"]), None));
    }

    #[test]
    fn a_description_the_registry_names_is_known_at_the_first_read() {
        let registry = Registry::parse(
            "<layoutList><layout><configItem><name>us</name><description>English (US)</description></configItem></layout><layout><configItem><name>de</name><description>German</description></configItem></layout></layoutList>",
        );
        let mut keyboards = Keyboards::default();
        let read = keyboards.read(&devices(vec![keyboard("us,de", "German", true)]), &registry);
        assert_eq!(read.1, Some(1));
        // learned all the same: the other layout is the other description
        let read = keyboards.read(
            &devices(vec![keyboard("us,de", "English (US)", true)]),
            &registry,
        );
        assert_eq!(read.1, Some(0));
    }

    #[test]
    fn a_layout_has_its_variant_in_its_id_and_its_registry_description_as_name() {
        let registry = Registry::parse(
            "<layoutList><layout><configItem><name>de</name><description>German</description></configItem><variantList><variant><configItem><name>nodeadkeys</name><description>German (no dead keys)</description></configItem></variant></variantList></layout></layoutList>",
        );
        let mut reply = keyboard("us,de,de", "", true);
        reply.variant = ",nodeadkeys".into();
        let (layouts, _) = Keyboards::default().read(&devices(vec![reply]), &registry);
        let ids: Vec<_> = layouts.iter().map(|layout| layout.id.as_str()).collect();
        assert_eq!(ids, ["us", "de(nodeadkeys)", "de"]);
        assert_eq!(layouts[1].name, "German (no dead keys)");
        assert_eq!(layouts[2].name, "German");
        // no registry entry: the id is the name
        assert_eq!(layouts[0].name, "us");
    }
}
