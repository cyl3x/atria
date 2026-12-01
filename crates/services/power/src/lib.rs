//! The power service: UPower's batteries and power source, and the power profile of
//! power-profiles-daemon or a daemon with its interface.
//!
//! [`Power`] publishes one [`PowerState`]. The crate owns the `Power` global of the `@atria`
//! library: [`PowerView`] is what it shows, and `ui/power.slint` is generated from it. D-Bus types
//! stay private; the state is plain data. The service sends no notifications: a low battery is
//! UPower's [`WarningLevel`] in the state and the `power-battery-low` event for the levels the
//! windows place a [`PowerBatteryAlert`] with.
//!
//! - **Two daemons, one service,** on the system bus the service is given
//!   ([`Backends::system`]): UPower, and the power profiles API of power-profiles-daemon
//!   (`org.freedesktop.UPower.PowerProfiles`, before 0.20 `net.hadess.PowerProfiles`), which tlp-pd
//!   and tuned-ppd implement too. Each is a part of the state, [`PowerState::batteries`] and
//!   [`PowerState::profiles`], `None` while its daemon isn't on the bus or hasn't answered. Parts
//!   come and go with their daemon's name within a run, so one daemon restarting doesn't blank the
//!   other. The service is unavailable only while neither is on the bus: a desktop has power
//!   profiles but no battery, a TLP laptop a battery but no profiles daemon, and either part alone
//!   is worth showing.
//! - **Names:** the current profiles name wins over the legacy one. power-profiles-daemon owns both
//!   and signals on both paths; only the followed name's object is mirrored. Every call goes to the
//!   followed daemon's unique name, so none can start a daemon or reach a newcomer under the same
//!   name. An owner that changes is forgotten in the mirror and read anew; the run ends only when
//!   no daemon is left.
//! - **Activation:** a run that finds UPower's name without owner pings it
//!   (`org.freedesktop.DBus.Peer.Ping`), which starts it through D-Bus activation where it's
//!   installed. The profiles daemon is never started: it conflicts with other power managers (TLP,
//!   auto-cpufreq), so one the user stopped stays stopped.
//! - **Reading:** the mirror follows UPower's manager (`OnBattery`), its display device (named by
//!   `GetDisplayDevice`), every device (`EnumerateDevices`) and the profiles daemon's object, and
//!   applies the values a `PropertiesChanged` carries: a battery's change costs no `GetAll`. A
//!   property a signal only invalidates is read again, and so is an object whose `GetAll` failed,
//!   on its next signal. On `DeviceAdded` and `DeviceRemoved` the service lists the devices again
//!   and follows exactly those paths (the argument's type changed between UPower versions, so it
//!   isn't read). A list or a display device UPower didn't answer, or answered too late, is asked
//!   again at the next change the mirror reports, and the rest goes on. The state is published
//!   once the manager, the display device and the list are read; a device not read yet is left
//!   out.
//! - **Devices:** [`Batteries::summary`] is `None` where the display device isn't present (no
//!   battery powers the computer). [`Batteries::devices`] are those with a battery: batteries and
//!   UPS first, then peripherals (mice, keyboards, headsets, as UPower finds them through HID++
//!   and BlueZ), each group by object path, which is the device's id. Line power and empty
//!   battery bays are left out. UPower takes the warning thresholds from its own configuration.
//! - **Low-battery warning:** the service warns for the union of the levels of every
//!   [`PowerBatteryAlert`] the windows place. After each publish the run compares the computer's
//!   summary battery with the levels: when it is discharging and its charge is below a level it
//!   hasn't warned for, it emits [`BatteryLow`] with the lowest such level and marks every level
//!   it fell below as warned. A level is armed again when the battery charges or its charge is 2
//!   percentage points above the level, so a gauge that wobbles around a level warns once. A
//!   level first seen, and the first reading of a run, find the battery already below it: if it is
//!   discharging, the event is sent once with the lowest such level. Without a placed element
//!   nothing is wanted and nothing is remembered.
//! - **Actions:** [`SetProfile`] sets `ActiveProfile` through `org.freedesktop.DBus.Properties.Set`
//!   on the followed name; the daemon checks polkit's `switch-profile`, which the active session's
//!   user has. A name the daemon doesn't offer is dropped, and a refusal is logged. The new
//!   profile shows when the daemon signals it.
//! - **Lease:** [`LeaseProfile`] sets the profile and keeps what was found; [`ReleaseProfile`]
//!   puts it back. The profile in the mirror after every change decides ownership: a profile that
//!   isn't the one the lease set was changed by someone else, which ends the lease and leaves the
//!   profile alone. [`SetProfile`] ends a lease too. After a write the service refreshes the
//!   profile object and waits for the read, so the decision never sees the value from before it.
//!   The lease is `power-profile.json` in [`Backends::leases`], settled at the start and whenever
//!   the daemon appears; with no daemon it waits. [`PowerState::profile_lease`] publishes it.
//! - **Recovery:** neither daemon at the start, or the last one leaving, is unavailable; a new run
//!   starts once either name has an owner. Every other [`Error`] is retried.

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
