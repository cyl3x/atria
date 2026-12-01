//! The power service: UPower's batteries and power source, and the power profile of
//! power-profiles-daemon or a daemon with its interface.
//!
//! [`Power`] is an actor on atria-core's runtime and publishes one [`PowerState`]. Both daemons
//! are read over D-Bus with zbus on the services thread through atria-dbus's property mirror: the
//! values a signal carries are applied as they come, and the state is a function of the mirror, so
//! it holds the daemons' own values rather than ones patched from events. Each daemon is a part of
//! the state that comes and goes with its bus name; the service is unavailable only while neither
//! is on the bus. Low-battery warnings are UPower's `WarningLevel` in the state, and the
//! `power-battery-low` event for the levels the windows place a [`PowerBatteryAlert`] with: the
//! service sends no notifications. A lease on the profile ([`LeaseProfile`]) is a temporary
//! override that restores only what it changed, even after a restart. D-Bus types stay private:
//! the state is plain data. The crate also declares the `Power` global of the `@atria` library:
//! [`PowerView`] is what it shows, and `ui/power.slint` is generated from it.
//!
//! # Notes
//!
//! - **Two daemons, one service,** on the system bus the service is given (`Backends::system()`):
//!   UPower, and the power profiles API of power-profiles-daemon
//!   (`org.freedesktop.UPower.PowerProfiles`, before 0.20 `net.hadess.PowerProfiles`), which tlp-pd
//!   and tuned-ppd implement too. Each is a part of the state, `batteries` and `profiles`, `None`
//!   while its daemon isn't on the bus or hasn't answered. Parts come and go with their daemon's
//!   name within a run, so one daemon restarting doesn't blank the other. The service is
//!   `Unavailable` only while neither is on the bus: a desktop has power profiles but no battery, a
//!   TLP laptop a battery but no profiles daemon, and either part alone is worth showing.
//! - **Names:** `Owners::follow` on UPower's name and both profile names (atria-dbus), which
//!   subscribes to `NameOwnerChanged` before it reads the owners, applies a burst in the bus's
//!   order; `any_bus_name` restarts the service. The current profiles name wins over the legacy
//!   one. power-profiles-daemon owns both and signals on both paths; only the followed name's
//!   object is mirrored. Every call goes to the followed daemon's unique name, so none can start a
//!   daemon or reach a newcomer under the same name. An owner that changes is `forget`-ed in the
//!   mirror and read anew; the run ends only when no daemon is left.
//! - **Activation:** a run that finds UPower's name without owner pings it
//!   (`atria_dbus::activate`: `org.freedesktop.DBus.Peer.Ping` to the well-known name), which
//!   starts it through D-Bus activation where it's installed. The profiles daemon is never started:
//!   it conflicts with other power managers (TLP, auto-cpufreq), so one the user stopped stays
//!   stopped.
//! - **Reading:** the mirror (`atria_dbus::Mirror`) follows UPower's manager
//!   (`OnBattery`), its display device (named by `GetDisplayDevice`), every device
//!   (`EnumerateDevices`) and the profiles daemon's object, and applies the values a
//!   `PropertiesChanged` carries: a battery's change costs no `GetAll`. A property a signal only
//!   invalidates is read again, and so is an object whose `GetAll` failed, on its next signal.
//!   `DeviceAdded` and `DeviceRemoved` come back from the mirror as signals; the service lists the
//!   devices again and follows exactly those paths (the argument's type changed between UPower
//!   versions, so it isn't read). A list or a display device UPower didn't answer, or answered
//!   too late, is asked again at the next change the mirror reports, and the rest goes on. The
//!   state is a pure function of the mirror (`read.rs`), published once the manager, the display
//!   device, and the list are read; a device not read yet is left out; a broken connection is
//!   `Retry`.
//! - **State:** the `DisplayDevice` is the summary a bar shows, `None` where it isn't present (no
//!   battery powers the computer). The devices are those with a battery: batteries and UPS first,
//!   then peripherals (mice, keyboards, headsets, as UPower finds them through HID++ and BlueZ),
//!   each group by object path, which is the device's id. Line power and empty battery bays are
//!   left out; `OnBattery` tells whether the computer runs on battery. A charge has the percentage
//!   (clamped to 0–100), the state, the time to empty or full (`None` at UPower's 0), the energy
//!   rate in watts (UPower's `EnergyRate`, 0 when unknown), the energy now and when full in
//!   watt-hours (`Energy`, `EnergyFull`, 0 when unknown), the health (`EnergyFull` over
//!   `EnergyFullDesign`, 0 to 1, 0 when either is unknown), the icon name, and the warning level
//!   (none, a UPS discharging, low, critical, action). The UI warns about a low battery from the
//!   level; the service sends no notifications, and UPower takes its thresholds from its own
//!   configuration.
//! - **Low-battery warning:** the elements [`PowerBatteryAlert`] the windows place carry the
//!   charge levels they want; the service warns for the union of their lists. After each publish
//!   the run compares the computer's summary battery with the levels (`warning.rs`): when it is
//!   discharging and its charge is below a level it hasn't warned for, it emits [`BatteryLow`]
//!   with the lowest such level and marks every level it fell below as warned. A level is armed
//!   again when the battery charges or its charge is 2 percentage points above the level, so a
//!   gauge that wobbles around a level warns once. A level first seen, and the first reading of a
//!   run, find the battery already below it: if it is discharging, the event is sent once with the
//!   lowest such level. Without a placed element nothing is wanted and nothing is remembered.
//! - **Actions:** [`SetProfile`] sets `ActiveProfile` through
//!   `org.freedesktop.DBus.Properties.Set` on the followed name; the daemon checks polkit's
//!   `switch-profile`, which the active session's user has. A name the daemon doesn't offer is
//!   dropped, and a refusal is logged. The new profile shows when the daemon signals it.
//! - **Lease:** [`LeaseProfile`] sets the profile and keeps what was found; [`ReleaseProfile`]
//!   puts it back. The profile in the mirror after every change decides
//!   ownership: a profile that isn't the one the lease set was changed by someone else, which ends
//!   the lease and leaves the profile alone. [`SetProfile`] ends a lease too. After a write the
//!   service refreshes the profile object and waits for the read, so the decision never sees the
//!   value from before it. The lease is `power-profile.json` in `Backends::leases` and is
//!   settled at the start and whenever the daemon appears; with no daemon it waits.
//!   `PowerState::profile_lease` publishes it.
//! - **Recovery:** neither daemon at the start, or the last one leaving, is `Unavailable`;
//!   `retry_when` is `any_bus_name`: it subscribes to the name changes, then asks for the owners,
//!   and the service restarts once either name has one. Everything else is `Retry`.

mod error;
mod profiles;
mod read;
mod service;
mod state;
mod upower;
mod view;
mod warning;

pub use error::Error;
pub use service::{Backends, Power};
pub use state::{
    Batteries, Charge, ChargeState, Device, DeviceId, DeviceKind, PowerState, ProfileName,
    Profiles, WarningLevel,
};
pub use view::{
    BatteryLow, LeaseProfile, PowerBatteryAlert, PowerCharge, PowerDevice, PowerView,
    ReleaseProfile, SetProfile,
};
