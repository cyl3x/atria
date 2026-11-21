//! The backlight service: the screens' and the keyboard's backlight devices and their brightness,
//! read from the kernel's backlight and leds classes in sysfs and written through logind.
//!
//! [`Backlight`] is an actor on atria-core's runtime and publishes one [`BacklightState`]. Changes
//! are seen through the kernel's uevents on tokio (no extra threads), and writes are logind's
//! `SetBrightness`, so the shell needs no write access to sysfs. Its backends (the sysfs
//! directories, the uevent source, the system bus) are given at construction ([`Backends`]). D-Bus
//! types stay private: the state is plain data. The crate also declares the `Backlight` global of
//! the `@atria` library: [`BacklightView`] is what it shows, and `ui/backlight.slint` is
//! generated from it.
//!
//! # Notes
//!
//! - **Devices** from `/sys/class/backlight/*`: `brightness` and `max_brightness`. Both are the
//!   class's cached values, so reading them doesn't reach the hardware and they're read in place;
//!   `actual_brightness` asks the driver and isn't read. The state lists every device, and
//!   `Backlight.screens` has them in that order, the one to show first: by `type`, `firmware`
//!   (ACPI), `platform`, `raw` (the GPU's register), as other tools prefer them, then by name. A
//!   device whose values don't parse, or whose maximum is 0, is left out.
//! - **Keyboards** are the LEDs of the leds class (`/sys/class/leds/*`) whose name contains
//!   `kbd_backlight` (`tpacpi::kbd_backlight`, `asus::kbd_backlight`, `dell::kbd_backlight`), with
//!   the same `brightness` and `max_brightness`; other LEDs (`input3::capslock`) aren't listed.
//!   They are `Backlight.keyboards`, by name, and `Backlight.keyboard` is the first; `screens`
//!   stays the screens'. The two classes' names can't meet in practice (an LED's name is
//!   `device:color:function` with colons, a backlight device's is a driver's name), and an `id` is
//!   looked up among the screens first. The global is available while sysfs can be read: a machine
//!   with a keyboard backlight and no screen backlight shows its keyboards, and one with neither
//!   shows empty lists.
//! - **Changes:** the kernel's uevents (`NETLINK_KOBJECT_UEVENT`, group 1) on a socket of the
//!   crate's own through `AsyncFd`: no libudev, no `udevadm monitor`. Every uevent of the
//!   `backlight` subsystem reads all devices again, a burst once; lost uevents (`ENOBUFS`) count as
//!   one. The backlight class sends a `change` uevent on every write to `brightness` through sysfs,
//!   whichever driver (`backlight_device_set_brightness` in `drivers/video/backlight/backlight.c`),
//!   and when a driver reports a hotkey change (`backlight_force_update`); `add` and `remove` as
//!   devices come and go. A change a driver makes without the class, such as i915 following a
//!   firmware request through the ACPI opregion, sends nothing, and nothing else notifies it either
//!   (the class's `sysfs_notify` on `actual_brightness` comes with the uevent), so there is no
//!   fallback. The leds class works differently and the service follows it in three ways:
//!   - **The service's own write** to a keyboard is followed by a read of that LED, since the
//!     class sends no uevent for a brightness write.
//!   - **A change by hardware or firmware** (Fn+Space) is announced only where the LED has
//!     `brightness_hw_changed`, which only LEDs whose driver can tell have; `poll()` on it wakes on
//!     a change, and a read gives the last level the hardware set, which may differ from the
//!     current brightness, or `ENODATA` before the first change
//!     (`Documentation/ABI/testing/sysfs-class-led` in the kernel).
//!     The service polls it through tokio's `AsyncFd` (registered for `PRIORITY`, which sysfs
//!     raises on a notify, and `READABLE`, which its mask always holds), reads it to arm the next
//!     notify, and reads `brightness`, not the file's value, which may differ. It follows the files
//!     only while a window reads `keyboards` or `keyboard`; a change in the meantime shows when one
//!     starts to. Where the file is missing, or a poll refuses it, nothing notifies, as for the
//!     screen's i915 case; the state is then current as of the last uevent, write or start.
//!   - **LEDs that come and go:** the uevents of the `leds` subsystem, whose names contain
//!     `kbd_backlight`, on the same socket. The leds class sends `add` and `remove`, no `change`.
//!
//!   A keyboard's change, however it comes, is the `backlight-keyboard-changed` event, apart from
//!   `backlight-screen-changed`, which the screens' on-screen display answers: a handler for one isn't
//!   shown the other's. An LED that appears sends none.
//! - **Always followed:** the uevent socket is followed whether or not a window reads a property,
//!   since a window that declares `backlight-screen-changed` (an on-screen display, hidden until it is
//!   needed) reads nothing and still has to hear the change.
//! - **Cost:** group 1 carries every subsystem's uevents, and the subsystem sits at no fixed offset
//!   in them, so no socket filter can select them: other uevents wake the services thread too. On a
//!   laptop running containers, that's a burst of about 70 network uevents every 5 minutes. udev's
//!   group 2 carries a hash of the subsystem for libudev's socket filter, which would avoid it, at
//!   the price of libudev or an `unsafe` `setsockopt`.
//! - **Writes:** logind's `SetBrightness("backlight", name, value)`, or `"leds"` for a keyboard, on
//!   `/org/freedesktop/login1/session/auto`, the caller's session or, for a systemd user service,
//!   its user's display session. logind refuses unless that session is its seat's active one and
//!   the caller owns it. [`SetBrightness`] is a fraction of the device's maximum, rounded to the
//!   nearest step of the device in its latest state, so `k / max` is step `k`, and the same
//!   fraction is the same step whatever the brightness is now. [`StepBrightness`] moves by the
//!   device's own steps from where the device is going, so keys in a row add up. A fraction above 0
//!   never writes step 0, which switches some panels off, and a step never goes below step 1;
//!   exactly 0 writes 0; a keyboard writes its nearest step, 0 included, and a step goes down to 0,
//!   since off is a keyboard's normal state. The uevent the write causes brings the new value into
//!   the state. The system bus is connected on the first write. A failed write is logged and the
//!   run goes on; so is one the bus or logind doesn't answer within 5 s (zbus waits forever by
//!   default, and a hung write would hold every later write to its device behind it), and its
//!   connection is made again for the next write.
//! - **Recovery:** no device, or no class directory, is no error: the lists are empty until a uevent
//!   brings a device. A sysfs directory that can't be listed, and a uevent socket that can't be
//!   opened or breaks, are `Retry`.
//! - **Backends are explicit** ([`Backends`]): the sysfs directories, the uevent source, and the
//!   system bus address. `Backends::system()` is the machine's; tests use a fake directory, and
//!   `Uevents::Socket` takes uevents in the kernel's format from a datagram socket the test sends
//!   to.

mod error;
mod hw;
mod service;
mod state;
mod uevent;
mod view;

pub use error::Error;
pub use service::{Backends, Backlight};
pub use state::{BacklightState, Device, DeviceName};
pub use uevent::Uevents;
pub use view::{
    BacklightDevice, BacklightView, KeyboardChanged, ScreenChanged, SetBrightness, StepBrightness,
};
