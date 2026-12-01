//! The [`Backlight`] service, an actor: the screens' and the keyboards' devices read again from
//! sysfs on every backlight or keyboard-LED uevent, on a hardware change a keyboard announces, and
//! after the service's own write to a keyboard; and writes through logind.
//!
//! **What holds the actor up:** nothing but the start. Writes go to logind on calls of their own,
//! ordered per device, so a slow logind never delays a uevent or another device's write.

use std::collections::HashMap;
use std::ffi::OsString;
use std::num::NonZeroU32;
use std::path::PathBuf;

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::error_chain;
use atria_dbus::Bus;
use tracing::{debug, warn};
use zbus::proxy::CacheProperties;
use zbus_systemd::login1::SessionProxy;

use crate::Error;
use crate::hw::{Watch, Watches};
use crate::state::{self, BacklightState, Device, DeviceName};
use crate::uevent::{Monitor, Uevents};
use crate::view::{
    BacklightView, KeyboardChanged, ScreenChanged, SetBrightness, StepBrightness, changes,
};

const SYSFS: &str = "/sys/class/backlight";
const LEDS: &str = "/sys/class/leds";
/// The caller's own session or, for a process outside one such as a systemd user service, its
/// user's display session.
const SESSION: &str = "/org/freedesktop/login1/session/auto";

/// What a device is, which decides where logind writes it and whether it may be off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// `/sys/class/backlight`: step 0 switches some panels off.
    Screen,
    /// `/sys/class/leds`: off is a normal state.
    Keyboard,
}

impl Class {
    /// The subsystem logind's `SetBrightness` takes.
    fn subsystem(self) -> &'static str {
        match self {
            Self::Screen => "backlight",
            Self::Keyboard => "leds",
        }
    }
}

/// Where the service finds its backends. Each is explicit, so that a test can't reach the real
/// ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The backlight class directory, `/sys/class/backlight`: one directory per device with its
    /// `type`, `brightness`, and `max_brightness` files.
    pub sysfs: PathBuf,
    /// The leds class directory, `/sys/class/leds`: the keyboard backlights are the LEDs named
    /// `…kbd_backlight`, with `brightness`, `max_brightness` and, where hardware changes are
    /// announced, `brightness_hw_changed`.
    pub leds: PathBuf,
    /// Where uevents about these devices come from.
    pub uevents: Uevents,
    /// The D-Bus address of the bus logind is on, the system bus.
    pub system_bus: String,
}

impl Backends {
    /// The machine's own: `/sys/class/backlight`, or the directory `$ATRIA_TEST_BACKLIGHT_SYSFS`
    /// names; `/sys/class/leds`, or `$ATRIA_TEST_LEDS_SYSFS`; the kernel's uevents, or the Unix
    /// socket `$ATRIA_TEST_BACKLIGHT_UEVENTS` names; and the system bus at
    /// `$DBUS_SYSTEM_BUS_ADDRESS` or, where that's unset, the standard address.
    /// A test session sets the three backlight variables, so a brightness change on the machine
    /// reaches nothing in it.
    #[must_use]
    pub fn system() -> Self {
        Self::from_environment(|name| std::env::var_os(name))
    }

    fn from_environment(var: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            sysfs: var("ATRIA_TEST_BACKLIGHT_SYSFS").map_or_else(|| SYSFS.into(), PathBuf::from),
            leds: var("ATRIA_TEST_LEDS_SYSFS").map_or_else(|| LEDS.into(), PathBuf::from),
            uevents: var("ATRIA_TEST_BACKLIGHT_UEVENTS")
                .map_or(Uevents::Kernel, |socket| Uevents::Socket(socket.into())),
            system_bus: atria_dbus::system_bus_address(),
        }
    }
}

/// The backlight service. A run opens the uevent monitor, publishes the devices read from sysfs,
/// then reads them again on every uevent about a backlight or a keyboard LED, on a hardware change
/// of a keyboard while a window reads one, and after each keyboard write. Writes go through
/// logind's `SetBrightness` on the shell's session, which works unprivileged for the session in
/// the foreground; the uevent that the write causes brings the new brightness into the state. Fails
/// with:
///
/// - every error, such as a uevent socket that breaks or a sysfs directory that can't be listed:
///   [`Recovery::Retry`](atria_core::Recovery). A machine without a backlight isn't one: the lists
///   are empty.
///
/// A write runs on a call of its own, so one that waits for logind holds nothing up; calls for a
/// device run in order and a newer write replaces the one waiting for it, so the device ends at
/// the last value. A write that fails (no system bus, no logind, logind refuses, no answer within
/// 5 s) is logged; it doesn't end the run.
#[derive(Debug)]
pub struct Backlight {
    system_bus: String,
    sysfs: PathBuf,
    leds: PathBuf,
    monitor: Monitor,
    devices: Vec<Device>,
    keyboards: Vec<Device>,
    /// The keyboards' `brightness_hw_changed`, one per keyboard, polled only while a window reads
    /// them.
    hw: Watches,
    /// logind's session of the shell, kept for the next write; `None` until the first one and
    /// after a failure, so that a broken or hung connection is made again.
    logind: Option<SessionProxy<'static>>,
    /// The step the latest write of a device goes to, until that write ends: a step asked before
    /// the uevent of an earlier one starts from there, not from the brightness the state still
    /// shows.
    targets: HashMap<DeviceName, u32>,
}

/// How a write ended, for the actor to take the session on and drop the target.
struct Written {
    class: Class,
    device: DeviceName,
    step: u32,
    session: Option<SessionProxy<'static>>,
}

impl Service for Backlight {
    const NAME: &'static str = "backlight";
    type Config = Backends;
    type State = BacklightState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<BacklightView>()
            .action(Self::set_brightness)
            .action(Self::step_brightness)
            .event::<ScreenChanged>()
            .event::<KeyboardChanged>();
    }

    #[expect(clippy::unused_async_trait_impl, reason = "nothing to await")]
    async fn start(config: &Backends, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        // before the first read, so a change in between isn't missed
        let monitor = Monitor::open(&config.uevents)?;
        let mut backlight = Self {
            system_bus: config.system_bus.clone(),
            sysfs: config.sysfs.clone(),
            leds: config.leds.clone(),
            monitor,
            devices: Vec::new(),
            keyboards: Vec::new(),
            hw: Watches::default(),
            logind: None,
            targets: HashMap::new(),
        };
        backlight.read(ctx)?;
        Ok(backlight)
    }

    /// The uevent socket, always: its changes are events for the windows that declare the handler,
    /// which no read of a property shows. The keyboards' hardware changes while a window reads
    /// them.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("uevents", |b| &mut b.monitor, Self::changed);
        if needs.reads(BacklightView::KEYBOARDS) {
            work.events("keyboard-hw", |b| &mut b.hw, Self::changed);
        }
        work
    }
}

impl Backlight {
    fn set_brightness(&mut self, set: SetBrightness, ctx: &mut Ctx<Self>) {
        let SetBrightness {
            device_id,
            brightness,
        } = set;
        let device = DeviceName(device_id);
        let Some((class, max)) = self.max_of(&device) else {
            warn!(%device, "no such backlight device, dropped a write");
            return;
        };
        let Some(step) = step(brightness, max, class) else {
            warn!(%device, brightness, "not a brightness, dropped a write");
            return;
        };
        self.write(class, device, step, ctx);
    }

    fn step_brightness(&mut self, step: StepBrightness, ctx: &mut Ctx<Self>) {
        let StepBrightness { device_id, steps } = step;
        let device = DeviceName(device_id);
        let Some((class, current)) = self.find(&device) else {
            warn!(%device, "no such backlight device, dropped a step");
            return;
        };
        let from = self
            .targets
            .get(&device)
            .copied()
            .unwrap_or(current.brightness);
        let to = stepped(from, steps, current.max, class);
        if to != from {
            self.write(class, device, to, ctx);
        }
    }

    fn changed(&mut self, changed: Result<(), Error>, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        changed?;
        let (screens, keyboards) = self.read(ctx)?;
        for change in changes(&screens, &self.devices) {
            ctx.emit(change);
        }
        for change in changes(&keyboards, &self.keyboards) {
            ctx.emit(KeyboardChanged::from(change));
        }
        Ok(())
    }

    /// Reads the devices from sysfs and publishes them; the screens and the keyboards before.
    fn read(&mut self, ctx: &mut Ctx<Self>) -> Result<(Vec<Device>, Vec<Device>), Error> {
        let devices = state::read_devices(&self.sysfs)?;
        let keyboards = state::read_keyboards(&self.leds)?;
        self.targets.retain(|name, _step| {
            devices
                .iter()
                .chain(&keyboards)
                .any(|device| device.name == *name)
        });
        self.watch(&keyboards);
        ctx.publish(BacklightState {
            devices: devices.clone(),
            keyboards: keyboards.clone(),
        });
        Ok((
            std::mem::replace(&mut self.devices, devices),
            std::mem::replace(&mut self.keyboards, keyboards),
        ))
    }

    /// Follows the hardware changes of `keyboards`: a keyboard that is new is opened once, one that
    /// went is dropped.
    fn watch(&mut self, keyboards: &[Device]) {
        self.hw
            .0
            .retain(|watch| keyboards.iter().any(|keyboard| keyboard.name == watch.name));
        for keyboard in keyboards {
            if !self.hw.0.iter().any(|watch| watch.name == keyboard.name) {
                self.hw
                    .0
                    .push(Watch::open(&self.leds, keyboard.name.clone()));
            }
        }
    }

    /// The device named `device` and what it is: a screen's first.
    fn find(&self, device: &DeviceName) -> Option<(Class, &Device)> {
        let named = |candidate: &&Device| candidate.name == *device;
        let screen = self.devices.iter().find(named).map(|d| (Class::Screen, d));
        screen.or_else(|| {
            self.keyboards
                .iter()
                .find(named)
                .map(|d| (Class::Keyboard, d))
        })
    }

    fn max_of(&self, device: &DeviceName) -> Option<(Class, NonZeroU32)> {
        self.find(device).map(|(class, device)| (class, device.max))
    }

    /// Starts the write of `step` as the latest call for `device`, through the kept session or,
    /// without one, a connection made first. Failures are logged by the call.
    fn write(&mut self, class: Class, device: DeviceName, step: u32, ctx: &mut Ctx<Self>) {
        self.targets.insert(device.clone(), step);
        let call = write_brightness(
            class,
            self.system_bus.clone(),
            self.logind.clone(),
            device.clone(),
            step,
        );
        ctx.spawn_in(device, call, Self::written);
    }

    /// A keyboard's write is followed by a read of it: the leds class sends no uevent for it.
    fn written(&mut self, done: Written, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let written = done.session.is_some();
        self.logind = done.session;
        if self.targets.get(&done.device) == Some(&done.step) {
            self.targets.remove(&done.device);
        }
        if written && done.class == Class::Keyboard {
            self.changed(Ok(()), ctx)?;
        }
        Ok(())
    }
}

/// Writes `step` through `logind`, connecting first without one. The session to keep for the
/// next write is `None` after a failure.
async fn write_brightness(
    class: Class,
    address: String,
    logind: Option<SessionProxy<'static>>,
    device: DeviceName,
    step: u32,
) -> Written {
    let session = match logind {
        Some(session) => Some(session),
        None => connect(&address)
            .await
            .map_err(|error| {
                let error = error_chain(error.as_ref());
                warn!(%device, step, error, "can't reach logind, dropped a write");
            })
            .ok(),
    };
    let Some(session) = session else {
        return Written {
            class,
            device,
            step,
            session: None,
        };
    };
    debug!(%device, step, "writing");
    let written = session
        .set_brightness(class.subsystem().to_owned(), device.0.clone(), step)
        .await;
    let session = match written {
        Ok(()) => Some(session),
        Err(error) => {
            let error = error_chain(&error);
            warn!(%device, step, error, "logind didn't write the brightness");
            None
        }
    };
    Written {
        class,
        device,
        step,
        session,
    }
}

/// Connects to the bus at `address` and addresses logind's session of the caller.
async fn connect(
    address: &str,
) -> Result<SessionProxy<'static>, Box<dyn std::error::Error + Send + Sync>> {
    let bus = Bus::connect(address).await?;
    Ok(SessionProxy::builder(bus.connection())
        .path(SESSION)
        .cache_properties(CacheProperties::No)
        .build()
        .await?)
}

/// The step `fraction` of the device's scale comes to, or `None` for NaN: the nearest one,
/// whatever the brightness is now, so a drag asking the same fraction twice writes the same
/// step. A fraction above 0 never rounds to step 0 of a screen, which switches some panels off;
/// exactly 0 writes 0, and a keyboard's nearest step may be 0.
fn step(fraction: f64, max: NonZeroU32, class: Class) -> Option<u32> {
    if fraction.is_nan() {
        return None;
    }
    let fraction = fraction.clamp(0.0, 1.0);
    let exact = fraction * f64::from(max.get());
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a whole number from 0 to max, which is a u32: the cast is exact"
    )]
    let step = exact.round() as u32;
    let kept_on = class == Class::Screen && step == 0 && fraction > 0.0;
    Some(if kept_on { 1 } else { step })
}

/// The step `steps` away from `from`, kept from step 1 to the highest for a screen: a key doesn't
/// switch a panel off, and a device that is off (step 0) can be brought up. A keyboard goes down
/// to step 0.
fn stepped(from: u32, steps: i32, max: NonZeroU32, class: Class) -> u32 {
    let lowest = u32::from(class == Class::Screen && from > 0);
    from.saturating_add_signed(steps).clamp(lowest, max.get())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use atria_core::actor::Needs;
    use atria_core::definition::{Demanded, Service as _, check_generated};
    use atria_headless_fakes::backlight::Sysfs;
    use atria_headless_fakes::logind::Logind;
    use atria_test_support::PrivateBus;
    use tempfile::TempDir;
    use tokio::time::timeout;

    use super::*;

    fn max(max: u32) -> NonZeroU32 {
        NonZeroU32::new(max).unwrap()
    }

    #[test]
    fn a_session_redirects_sysfs_and_uevents_away_from_the_machine() {
        let machine = Backends::from_environment(|_| None);
        assert_eq!(machine.sysfs, PathBuf::from("/sys/class/backlight"));
        assert_eq!(machine.leds, PathBuf::from("/sys/class/leds"));
        assert_eq!(machine.uevents, Uevents::Kernel);

        let session = Backends::from_environment(|name| match name {
            "ATRIA_TEST_BACKLIGHT_SYSFS" => Some("/s/backlight".into()),
            "ATRIA_TEST_LEDS_SYSFS" => Some("/s/leds".into()),
            "ATRIA_TEST_BACKLIGHT_UEVENTS" => Some("/s/backlight.sock".into()),
            _ => None,
        });
        assert_eq!(session.sysfs, PathBuf::from("/s/backlight"));
        assert_eq!(session.leds, PathBuf::from("/s/leds"));
        assert_eq!(
            session.uevents,
            Uevents::Socket(PathBuf::from("/s/backlight.sock"))
        );
    }

    #[test]
    fn a_fraction_rounds_to_the_nearest_step() {
        assert_eq!(step(0.0, max(400), Class::Screen), Some(0));
        assert_eq!(step(0.5, max(400), Class::Screen), Some(200));
        assert_eq!(step(1.0, max(400), Class::Screen), Some(400));
        assert_eq!(step(0.33, max(7), Class::Screen), Some(2));
        assert_eq!(step(0.36, max(7), Class::Screen), Some(3));
    }

    #[test]
    fn every_step_divided_by_max_comes_back_to_itself() {
        for scale in [1, 7, 15, 255, 400, 96_000, u32::MAX] {
            for brightness in [0, 1, scale / 3, scale - 1, scale] {
                let fraction = f64::from(brightness) / f64::from(scale);
                assert_eq!(
                    step(fraction, max(scale), Class::Screen),
                    Some(brightness),
                    "{brightness} / {scale}"
                );
            }
        }
    }

    #[test]
    fn a_fraction_outside_0_to_1_is_clamped_and_nan_is_none() {
        assert_eq!(step(-0.2, max(400), Class::Screen), Some(0));
        assert_eq!(step(1.5, max(400), Class::Screen), Some(400));
        assert_eq!(step(f64::INFINITY, max(400), Class::Screen), Some(400));
        assert_eq!(step(f64::NEG_INFINITY, max(400), Class::Screen), Some(0));
        assert_eq!(step(f64::NAN, max(400), Class::Screen), None);
    }

    /// A drag asks the fractions its pointer passes, one after the other, while the device's
    /// brightness follows each write: the same fraction is the same step whatever it was.
    #[test]
    fn a_fraction_comes_to_the_same_step_whatever_the_device_shows() {
        for fraction in [0.44, 0.45, 0.46, 0.47] {
            assert_eq!(step(fraction, max(7), Class::Screen), Some(3), "{fraction}");
        }
    }

    #[test]
    fn a_request_above_zero_never_writes_zero() {
        assert_eq!(step(0.01, max(30), Class::Screen), Some(1));
        assert_eq!(step(0.0, max(30), Class::Screen), Some(0));
    }

    #[test]
    fn a_step_moves_the_device_by_its_own_steps_within_1_and_the_highest() {
        assert_eq!(stepped(3, 1, max(7), Class::Screen), 4);
        assert_eq!(stepped(3, -1, max(7), Class::Screen), 2);
        assert_eq!(stepped(7, 1, max(7), Class::Screen), 7);
        assert_eq!(stepped(1, -1, max(7), Class::Screen), 1);
        assert_eq!(stepped(0, 1, max(7), Class::Screen), 1);
        assert_eq!(stepped(0, -1, max(7), Class::Screen), 0);
        assert_eq!(stepped(398, 5, max(400), Class::Screen), 400);
        assert_eq!(stepped(5, i32::MIN, max(400), Class::Screen), 1);
        assert_eq!(
            stepped(5, i32::MAX, max(u32::MAX), Class::Screen),
            5 + i32::MAX as u32
        );
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Backlight::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    /// The actor started on a fake sysfs with one 7-step device at step 3 and a fake logind.
    async fn started(
        dir: &TempDir,
        bus: &PrivateBus,
    ) -> (
        Backlight,
        Ctx<Backlight>,
        Logind,
        tokio::sync::mpsc::UnboundedReceiver<String>,
    ) {
        let sysfs = Sysfs::at(
            dir.path().join("backlight"),
            dir.path().join("uevents.sock"),
        )
        .unwrap();
        sysfs.reset().unwrap();
        sysfs.create("acpi_video0", "firmware", 3, 7).unwrap();
        let (logind, writes) = Logind::start(&bus.address, Logind::permissive())
            .await
            .unwrap();
        // the fake's own tree is the one the service reads: a write changes it
        logind
            .writes_brightness_to(
                Sysfs::at(
                    dir.path().join("backlight"),
                    dir.path().join("uevents.sock"),
                )
                .unwrap(),
            )
            .await;
        let config = Backends {
            sysfs: dir.path().join("backlight"),
            leds: dir.path().join("leds"),
            uevents: Uevents::Socket(dir.path().join("uevents.sock")),
            system_bus: bus.address.clone(),
        };
        let mut ctx = Ctx::detached();
        let backlight = Backlight::start(&config, &mut ctx).await.unwrap();
        (backlight, ctx, logind, writes)
    }

    #[test]
    fn a_read_of_the_first_keyboard_counts_as_a_read_of_the_list() {
        let definition = Backlight::definition();
        let global = definition.globals.first().unwrap();
        for name in ["keyboard", "has-keyboard"] {
            let property = global.properties.iter().find(|p| p.name == name).unwrap();
            let read = property.read.unwrap().property;
            assert_eq!(read, BacklightView::KEYBOARDS, "{name}");
            let mut demanded = Demanded::default();
            demanded.read(read);
            let demand = definition.demand(&demanded, &mut |_| {});
            assert!(demand.reads(BacklightView::KEYBOARDS), "{name}");
        }
    }

    #[test]
    fn work_follows_the_uevents_whatever_the_windows_need() {
        let dir = TempDir::new().unwrap();
        let config = Backends {
            sysfs: dir.path().to_owned(),
            leds: dir.path().join("leds"),
            uevents: Uevents::Socket(dir.path().join("uevents.sock")),
            system_bus: String::new(),
        };
        let sysfs = Sysfs::at(dir.path().to_owned(), dir.path().join("uevents.sock")).unwrap();
        sysfs.create("acpi_video0", "firmware", 3, 7).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut ctx = Ctx::detached();
            let backlight = Backlight::start(&config, &mut ctx).await.unwrap();
            assert_eq!(backlight.work(&Needs::default()).described(), ["uevents"]);
        });
    }

    #[test]
    fn work_follows_the_keyboards_hardware_changes_only_while_a_window_shows_them() {
        let dir = TempDir::new().unwrap();
        let config = Backends {
            sysfs: dir.path().to_owned(),
            leds: dir.path().join("leds"),
            uevents: Uevents::Socket(dir.path().join("uevents.sock")),
            system_bus: String::new(),
        };
        let sysfs = Sysfs::at(dir.path().to_owned(), dir.path().join("uevents.sock")).unwrap();
        sysfs.create("acpi_video0", "firmware", 3, 7).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut ctx = Ctx::detached();
            let backlight = Backlight::start(&config, &mut ctx).await.unwrap();
            let reading = Needs::<Backlight>::default().read(BacklightView::KEYBOARDS);
            assert_eq!(
                backlight.work(&reading).described(),
                ["uevents", "keyboard-hw"]
            );
            let nothing = Needs::default();
            assert_eq!(backlight.work(&nothing).described(), ["uevents"]);
        });
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_its_write_settles_into_logind() {
        let (dir, bus) = (TempDir::new().unwrap(), PrivateBus::start());
        let (mut backlight, mut ctx, _logind, mut writes) = started(&dir, &bus).await;

        backlight.set_brightness(
            SetBrightness {
                device_id: "acpi_video0".into(),
                brightness: 0.9,
            },
            &mut ctx,
        );
        Ctx::settle(&mut backlight, &mut ctx).await.unwrap();
        assert_eq!(
            timeout(Duration::from_secs(30), writes.recv())
                .await
                .unwrap(),
            Some("SetBrightness backlight acpi_video0 6".to_owned())
        );
        assert!(backlight.targets.is_empty(), "the write ended");
    }

    #[tokio::test]
    async fn a_step_starts_from_the_write_still_out_not_from_the_state() {
        let (dir, bus) = (TempDir::new().unwrap(), PrivateBus::start());
        let (mut backlight, mut ctx, _logind, mut writes) = started(&dir, &bus).await;
        let step = |steps| StepBrightness {
            device_id: "acpi_video0".into(),
            steps,
        };

        backlight.step_brightness(step(1), &mut ctx);
        backlight.step_brightness(step(1), &mut ctx);
        assert_eq!(
            backlight.targets.get(&DeviceName("acpi_video0".into())),
            Some(&5)
        );
        Ctx::settle(&mut backlight, &mut ctx).await.unwrap();
        let mut seen = Vec::new();
        while let Ok(Some(write)) = timeout(Duration::from_millis(200), writes.recv()).await {
            seen.push(write);
        }
        // the first write may be replaced while it waits; the last one ends at 5
        assert_eq!(
            seen.last().map(String::as_str),
            Some("SetBrightness backlight acpi_video0 5")
        );
    }

    #[tokio::test]
    async fn a_write_that_logind_refuses_leaves_no_target() {
        let (dir, bus) = (TempDir::new().unwrap(), PrivateBus::start());
        let (mut backlight, mut ctx, logind, mut writes) = started(&dir, &bus).await;
        logind.refuse_brightness(1).await;

        backlight.step_brightness(
            StepBrightness {
                device_id: "acpi_video0".into(),
                steps: 1,
            },
            &mut ctx,
        );
        Ctx::settle(&mut backlight, &mut ctx).await.unwrap();
        assert_eq!(
            writes.recv().await,
            Some("SetBrightness backlight acpi_video0 4".to_owned())
        );
        assert!(backlight.targets.is_empty());
        assert!(backlight.logind.is_none(), "a failed session is made again");
    }
}
