//! What the `Backlight` global declares: the view types its `.slint` file is generated from, the
//! projection from the published [`BacklightState`] onto them, its actions and its event.

use atria_core::definition::{Action, Event, Project, Shape, View};

use crate::{BacklightState, Device};

/// One backlight device: a screen's or a keyboard's.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct BacklightDevice {
    /// The kernel's name for it, such as `intel_backlight` or `tpacpi::kbd_backlight`, which
    /// `Backlight.set-brightness` takes.
    pub id: String,
    /// Its brightness, 0 to 1.
    pub brightness: f64,
    /// How many hardware steps its scale has, at least 1: one step is `1 / steps`.
    pub steps: u32,
}

/// The screen's and the keyboard's backlights, from the backlight service.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Backlight",
    availability,
    available_doc = "Whether the backlights can be read from sysfs; `screens` and `keyboards` are \
                     empty while they can't, and while the machine has none."
)]
pub struct BacklightView {
    /// Every screen's backlight, by the kernel's interface type as other tools prefer them (ACPI
    /// `firmware`, then `platform`, then the GPU's `raw` register, then any other type), then by
    /// name: the first is the one to show. The `id`s stay while the device exists.
    #[view(key = id)]
    pub screens: Vec<BacklightDevice>,
    /// The main screen backlight, the first of `screens`: the one to show; meaningful while
    /// `has-screen`.
    #[view(has_doc = "Whether `screen` is known: it is meaningful only while this is true.")]
    pub screen: Option<BacklightDevice>,
    /// Every keyboard backlight, by the kernel's name (LEDs of the `leds` class named
    /// `…kbd_backlight`), usually none or one. Its brightness has few steps and 0 is a normal
    /// state, off. The `id`s stay while the device exists. Empty while `available` is false.
    #[view(key = id, watched)]
    pub keyboards: Vec<BacklightDevice>,
    /// The first of `keyboards`; meaningful while `has-keyboard`.
    #[view(
        from = keyboards,
        has_doc = "Whether `keyboard` is known: it is meaningful only while this is true."
    )]
    pub keyboard: Option<BacklightDevice>,
}

impl Project<BacklightState> for BacklightView {
    fn project(state: &BacklightState, (): &()) -> Self {
        Self {
            screens: state.devices.iter().map(device).collect(),
            screen: state.devices.first().map(device),
            keyboards: state.keyboards.iter().map(device).collect(),
            keyboard: state.keyboards.first().map(device),
        }
    }
}

/// Sets the device `device-id`, a screen's or a keyboard's, to `brightness`, absolute: 0 to 1.
///
/// The brightness is rounded to the nearest of the device's steps, so `k / steps` sets step `k`
/// exactly. One outside 0 to 1 is clamped and NaN is ignored. For a screen, above 0 never writes
/// step 0, which switches some panels off; exactly 0 does. A keyboard takes its nearest step, 0
/// included. A newer value for a device replaces one that waits.
#[derive(Debug, Action)]
#[action(setter, target = device_id)]
pub struct SetBrightness {
    /// The device.
    pub device_id: String,
    /// The brightness, 0 to 1.
    pub brightness: f64,
}

/// Moves the device `device-id`, a screen's or a keyboard's, by `steps` of its own hardware steps.
///
/// What a key or the wheel does: one step whatever the device's scale, up for a positive number.
/// It stops at the highest step and, for a screen, at step 1, so a key never switches a panel off
/// (`set-brightness` with 0 does); a keyboard goes down to 0. Steps in a row add up, also before
/// the first one has reached the device.
#[derive(Debug, Action)]
#[action(command)]
pub struct StepBrightness {
    /// The device.
    pub device_id: String,
    /// How many steps to move, negative to go down.
    pub steps: i32,
}

/// A screen's brightness changed, whoever changed it (a key, another program). Never for the
/// first state after the service starts, or for a screen that appeared.
#[derive(Debug, Clone, PartialEq, Event)]
pub struct ScreenChanged {
    /// The screen, as `BacklightDevice.id`.
    pub id: String,
    /// Its new brightness, 0 to 1.
    pub brightness: f64,
}

/// A keyboard's brightness changed, whoever changed it (a key, the firmware, another program).
/// Never for the first state after the service starts, or for a keyboard that appeared. Apart from
/// `backlight-screen-changed`, which a screen's display answers.
#[derive(Debug, Clone, PartialEq, Event)]
pub struct KeyboardChanged {
    /// The keyboard, as `BacklightDevice.id`.
    pub id: String,
    /// Its new brightness, 0 to 1.
    pub brightness: f64,
}

impl From<ScreenChanged> for KeyboardChanged {
    fn from(ScreenChanged { id, brightness }: ScreenChanged) -> Self {
        Self { id, brightness }
    }
}

/// The events `after` brings next to the devices published `before` in the same run: a device
/// that was there with another brightness.
pub(crate) fn changes(before: &[Device], after: &[Device]) -> Vec<ScreenChanged> {
    after
        .iter()
        .filter(|device| {
            before
                .iter()
                .any(|old| old.name == device.name && old.brightness != device.brightness)
        })
        .map(|device| ScreenChanged {
            id: device.name.0.clone(),
            brightness: fraction(device),
        })
        .collect()
}

fn fraction(device: &Device) -> f64 {
    f64::from(device.brightness) / f64::from(device.max.get())
}

fn device(device: &Device) -> BacklightDevice {
    BacklightDevice {
        id: device.name.0.clone(),
        brightness: fraction(device),
        steps: device.max.get(),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::num::NonZeroU32;

    use atria_core::definition::{Callback as _, Service as _, Value};
    use atria_test_support::Properties;

    use super::*;
    use crate::{Backlight, DeviceName};

    fn device_of(name: &str, brightness: u32, max: u32) -> Device {
        Device {
            name: DeviceName(name.into()),
            brightness,
            max: NonZeroU32::new(max).unwrap(),
        }
    }

    fn state() -> BacklightState {
        BacklightState {
            devices: vec![
                device_of("acpi_video0", 3, 7),
                device_of("intel_backlight", 50, 100),
            ],
            keyboards: vec![device_of("tpacpi::kbd_backlight", 0, 2)],
        }
    }

    #[test]
    fn a_brightness_is_a_fraction_of_the_devices_own_scale() {
        let view = BacklightView::project(&state(), &());
        assert_eq!(view.screens.len(), 2);
        assert_eq!(view.screens[0].id, "acpi_video0");
        assert_eq!(view.screens[0].brightness, 3.0 / 7.0);
        assert_eq!(view.screens[0].steps, 7);
        assert_eq!(view.screens[1].brightness, 0.5);
    }

    #[test]
    fn the_keyboards_are_listed_beside_the_screens() {
        let view = BacklightView::project(&state(), &());
        assert_eq!(view.screens.len(), 2);
        assert_eq!(view.keyboards.len(), 1);
        assert_eq!(view.keyboards[0].id, "tpacpi::kbd_backlight");
        assert_eq!(view.keyboards[0].brightness, 0.0);
        assert_eq!(view.keyboards[0].steps, 2);
        assert_eq!(view.keyboard, view.keyboards.first().cloned());
        let mut state = state();
        state.keyboards.clear();
        let view = BacklightView::project(&state, &());
        assert_eq!((view.keyboards.len(), view.keyboard), (0, None));
    }

    #[test]
    fn the_main_device_is_the_first_and_none_without_devices() {
        let mut state = state();
        assert_eq!(
            BacklightView::project(&state, &()).screen.map(|d| d.id),
            Some("acpi_video0".into())
        );
        state.devices.clear();
        assert_eq!(BacklightView::project(&state, &()).screen, None);
        let definition = Backlight::definition();
        let shown = Properties::of(&definition.globals[0], Some(&state));
        assert_eq!(shown.get("has-screen"), Some(&Value::Bool(false)));
    }

    #[test]
    fn a_brightness_change_of_a_device_that_was_there_is_an_event() {
        let before = state().devices;
        let mut after = before.clone();
        after[1].brightness = 25;
        assert_eq!(
            changes(&before, &after),
            [ScreenChanged {
                id: "intel_backlight".into(),
                brightness: 0.25
            }]
        );
        assert_eq!(changes(&before, &before), []);
    }

    #[test]
    fn each_device_changes_on_its_own() {
        let before = state().devices;
        let mut after = before.clone();
        after[0].brightness = 4;
        after[1].brightness = 60;
        assert_eq!(changes(&before, &after).len(), 2);
        after[0].brightness = 3;
        let changed = changes(&before, &after);
        assert_matches!(changed.as_slice(), [ScreenChanged { id, .. }] if id == "intel_backlight");
    }

    #[test]
    fn a_device_that_appears_or_goes_is_no_event() {
        let before = state().devices;
        assert_eq!(changes(&[], &before), [], "all of them appeared");
        assert_eq!(changes(&before, &before[..1]), [], "one went");
        let mut after = before[..1].to_vec();
        after.push(device_of("new", 9, 10));
        assert_eq!(changes(&before[..1], &after), []);
    }

    #[test]
    fn the_actions_take_their_callbacks_arguments() {
        let set =
            SetBrightness::parse(&[Value::from("intel_backlight"), Value::Number(0.25)], None)
                .unwrap();
        assert_eq!(
            (set.device_id.as_str(), set.brightness),
            ("intel_backlight", 0.25)
        );
        let step = StepBrightness::parse(&[Value::from("acpi_video0"), Value::Number(-1.0)], None)
            .unwrap();
        assert_eq!((step.device_id.as_str(), step.steps), ("acpi_video0", -1));
    }
}
