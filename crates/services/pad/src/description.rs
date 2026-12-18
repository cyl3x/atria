//! What an input device says about itself, and which devices are game controllers the service
//! reads.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Layout;
use crate::codes::{ABS_X, ABS_Y, BTN_MODE, BTN_SOUTH};

/// The vendor id of Microsoft's controllers.
const MICROSOFT: u16 = 0x045e;
/// The vendor id of Valve's controllers, whose buttons read A, B, X and Y where Xbox's do.
const VALVE: u16 = 0x28de;

/// Where uinput's devices are in sysfs, whoever made them and whatever they're called.
const UINPUT: &str = "/sys/devices/virtual/input";

/// An input device as the service sees it: what it reads from an evdev node's ioctls and sysfs,
/// and what a fake controller's description file holds
/// ([`Controllers::Sockets`](crate::Controllers::Sockets)).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    /// The device's name (`EVIOCGNAME`).
    pub name: String,
    /// Its physical location (`EVIOCGPHYS`), such as `usb-0000:00:14.0-2/input0` or a Bluetooth
    /// adapter's address; empty when it has none. Logged only: a virtual device sets what it
    /// likes.
    pub phys: String,
    /// Its unique identifier (`EVIOCGUNIQ`), such as a Bluetooth controller's address; empty when
    /// it has none. Logged only.
    pub uniq: String,
    /// The input device's directory in sysfs, resolved, such as
    /// `/sys/devices/pci0000:00/…/input/input12`. uinput's devices are under
    /// `/sys/devices/virtual/input/`; a Bluetooth controller (through uhid, under
    /// `/sys/devices/virtual/misc/uhid/`) is as real as one on USB.
    pub sysfs: PathBuf,
    /// The driver of the device it belongs to, such as `xpad` or `playstation`; empty when
    /// unknown.
    pub driver: String,
    /// The vendor id (`EVIOCGID`), on every transport; `0` when a fake leaves it out.
    #[serde(default)]
    pub vendor: u16,
    /// The key and button codes it reports (`EV_KEY`).
    pub keys: Vec<u16>,
    /// Its absolute axes (`EV_ABS`) with their ranges.
    pub axes: Vec<Axis>,
}

/// An absolute axis and its range (`EVIOCGABS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Axis {
    /// The axis code, such as `ABS_X` (0).
    pub code: u16,
    /// The lowest value it reports.
    pub min: i32,
    /// The highest value it reports.
    pub max: i32,
    /// Around the centre, values this close to it count as the centre.
    pub flat: i32,
}

/// Whether the service reads a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Controller,
    /// Made through uinput: Steam Input's mirrors of real controllers, other programs' virtual
    /// controllers, the service's own pointer. Reading them would deliver every press twice.
    Virtual,
    NotAController,
}

impl Description {
    pub(crate) fn verdict(&self) -> Verdict {
        if self.sysfs.starts_with(Path::new(UINPUT)) {
            Verdict::Virtual
        } else if self.has_key(BTN_SOUTH)
            && self.has_key(BTN_MODE)
            && self.axis(ABS_X).is_some()
            && self.axis(ABS_Y).is_some()
        {
            Verdict::Controller
        } else {
            Verdict::NotAController
        }
    }

    /// Xbox labels for `xpad` and for any Microsoft or Valve controller (an Xbox pad over Bluetooth
    /// comes through another driver); the rest are named by position.
    pub(crate) fn layout(&self) -> Layout {
        if self.driver == "xpad" || matches!(self.vendor, MICROSOFT | VALVE) {
            Layout::Xbox
        } else {
            Layout::PlayStation
        }
    }

    pub(crate) fn has_key(&self, code: u16) -> bool {
        self.keys.contains(&code)
    }

    pub(crate) fn axis(&self, code: u16) -> Option<Axis> {
        self.axes.iter().find(|axis| axis.code == code).copied()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::codes::*;

    const STICK: [u16; 4] = [ABS_X, ABS_Y, ABS_RX, ABS_RY];

    /// A `DualSense` on USB, as hid-playstation describes it: trigger buttons and analog triggers.
    pub(crate) fn dualsense() -> Description {
        let mut axes: Vec<Axis> = STICK
            .iter()
            .chain(&[ABS_Z, ABS_RZ])
            .map(|&code| Axis {
                code,
                min: 0,
                max: 255,
                flat: 0,
            })
            .collect();
        axes.extend([ABS_HAT0X, ABS_HAT0Y].map(|code| Axis {
            code,
            min: -1,
            max: 1,
            flat: 0,
        }));
        Description {
            name: "Sony Interactive Entertainment DualSense Wireless Controller".into(),
            phys: "usb-0000:00:14.0-2/input3".into(),
            uniq: "a0:ab:51:00:00:01".into(),
            sysfs: "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.3/0003:054C:0CE6.0005/input/input31".into(),
            driver: "playstation".into(),
            vendor: 0x054c,
            keys: vec![
                BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_TL2, BTN_TR2,
                0x13a, 0x13b, BTN_MODE, 0x13d, 0x13e,
            ],
            axes,
        }
    }

    /// An Xbox 360 pad on xpad: no trigger buttons, the triggers as axes, the D-pad as a hat.
    pub(crate) fn xbox() -> Description {
        let mut axes: Vec<Axis> = STICK
            .iter()
            .map(|&code| Axis {
                code,
                min: -32768,
                max: 32767,
                flat: 128,
            })
            .collect();
        axes.extend([ABS_Z, ABS_RZ].map(|code| Axis {
            code,
            min: 0,
            max: 255,
            flat: 0,
        }));
        axes.extend([ABS_HAT0X, ABS_HAT0Y].map(|code| Axis {
            code,
            min: -1,
            max: 1,
            flat: 0,
        }));
        Description {
            name: "Microsoft X-Box 360 pad".into(),
            phys: "usb-0000:00:14.0-1/input0".into(),
            uniq: String::new(),
            sysfs: "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-1/1-1:1.0/input/input20".into(),
            driver: "xpad".into(),
            vendor: 0x045e,
            keys: vec![
                BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, 0x13a, 0x13b, BTN_MODE,
                0x13d, 0x13e,
            ],
            axes,
        }
    }

    #[test]
    fn controllers_have_a_face_button_a_mode_button_and_a_stick() {
        assert_eq!(dualsense().verdict(), Verdict::Controller);
        assert_eq!(xbox().verdict(), Verdict::Controller);

        let keyboard = Description {
            name: "AT Translated Set 2 keyboard".into(),
            sysfs: "/sys/devices/platform/i8042/serio0/input/input0".into(),
            keys: vec![KEY_ESC, KEY_ENTER, KEY_UP],
            ..Description::default()
        };
        assert_eq!(keyboard.verdict(), Verdict::NotAController);

        // the DualSense's other two devices: accelerometer axes, but no buttons
        let motion = Description {
            name: "Sony Interactive Entertainment DualSense Wireless Controller Motion Sensors"
                .into(),
            keys: Vec::new(),
            ..dualsense()
        };
        assert_eq!(motion.verdict(), Verdict::NotAController);
        let touchpad = Description {
            keys: vec![BTN_LEFT, 0x14a],
            ..dualsense()
        };
        assert_eq!(touchpad.verdict(), Verdict::NotAController);
    }

    #[test]
    fn a_uinput_device_is_virtual_whatever_its_name_phys_and_uniq() {
        // Steam Input's mirror copies a real pad's name; others set a phys that looks real
        let steam = Description {
            name: "Microsoft X-Box 360 pad 0".into(),
            phys: "usb-0000:00:14.0-1/input0".into(),
            sysfs: "/sys/devices/virtual/input/input40".into(),
            driver: String::new(),
            ..xbox()
        };
        assert_eq!(steam.verdict(), Verdict::Virtual);
        let mirror = Description {
            uniq: dualsense().uniq,
            sysfs: "/sys/devices/virtual/input/input41".into(),
            ..dualsense()
        };
        assert_eq!(mirror.verdict(), Verdict::Virtual);
        // BlueZ's media keys device has the adapter's address as its phys
        let media = Description {
            name: "laptop (AVRCP)".into(),
            phys: "ac:3d:cb:00:00:01".into(),
            sysfs: "/sys/devices/virtual/input/input26".into(),
            keys: vec![0xa4, 0xa3],
            ..Description::default()
        };
        assert_eq!(media.verdict(), Verdict::Virtual);
        let own = Description {
            name: "atria pad".into(),
            sysfs: "/sys/devices/virtual/input/input42".into(),
            keys: vec![BTN_LEFT, BTN_RIGHT, KEY_UP],
            ..Description::default()
        };
        assert_eq!(own.verdict(), Verdict::Virtual);
    }

    #[test]
    fn a_bluetooth_controller_through_uhid_is_real() {
        let bluetooth = Description {
            phys: "ac:3d:cb:00:00:01".into(),
            uniq: "a0:ab:51:00:00:01".into(),
            sysfs: "/sys/devices/virtual/misc/uhid/0005:054C:0CE6.0006/input/input32".into(),
            ..dualsense()
        };
        assert_eq!(bluetooth.verdict(), Verdict::Controller);
        // a path that merely starts with the same letters
        let near = Description {
            sysfs: "/sys/devices/virtual/input-like/input1".into(),
            ..dualsense()
        };
        assert_eq!(near.verdict(), Verdict::Controller);
    }

    #[test]
    fn a_microsoft_controller_has_xbox_labels_whatever_its_driver_and_transport() {
        // an Xbox Wireless Controller over Bluetooth, through uhid and hid-microsoft
        let bluetooth = Description {
            driver: "microsoft".into(),
            sysfs: "/sys/devices/virtual/misc/uhid/0005:045E:0B13.0007/input/input33".into(),
            ..xbox()
        };
        assert_eq!(bluetooth.verdict(), Verdict::Controller);
        assert_eq!(bluetooth.layout(), Layout::Xbox);
        // the vendor of a fake that leaves it out is none
        let described: Description = serde_json::from_str(
            r#"{"name":"","phys":"","uniq":"","sysfs":"","driver":"","keys":[],"axes":[]}"#,
        )
        .unwrap();
        assert_eq!(described.vendor, 0);
    }

    #[test]
    fn xpad_pads_have_xbox_labels_and_the_rest_playstation_ones() {
        assert_eq!(xbox().layout(), Layout::Xbox);
        assert_eq!(dualsense().layout(), Layout::PlayStation);
        let unknown = Description {
            driver: String::new(),
            ..dualsense()
        };
        assert_eq!(unknown.layout(), Layout::PlayStation);
    }

    #[test]
    fn valves_controllers_have_xbox_labels() {
        let steam = Description {
            driver: "hid-steam".into(),
            vendor: 0x28de,
            ..dualsense()
        };
        assert_eq!(steam.layout(), Layout::Xbox);
    }
}
