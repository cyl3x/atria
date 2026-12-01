//! The [`Power`] service: follows UPower and the power profiles daemon, publishes what they report
//! as [`PowerState`], sets the profile and keeps a lease on it.
//!
//! **What holds the actor up:** a profile write goes to the daemon on a call of its own, so
//! UPower's signals and the actions go on meanwhile; the writes queue in the actor, one in
//! flight, because a lease's start and end read the profile the write before them left. The
//! start, a daemon that comes or goes, the reads that follow a signal naming a device, and the
//! read that follows a write run on the actor, each call bounded by the 5 s timeout: actions and
//! signals wait for them meanwhile. The lease file is written on the blocking pool.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use atria_core::actor::{Ctx, Needs, RetryWhen, Service, Surface, Work};
use atria_core::error_chain;
use atria_dbus::{Bus, Changes, Mirror, Name, Owners, activate, any_bus_name};
use atria_lease::{Lease, Store};
use tracing::{debug, warn};
use zbus::OwnedObjectPath;

use crate::Error;
use crate::profiles::{self, Api};
use crate::read::{Followed, ProfilesLink, UPowerLink, state};
use crate::state::{PowerState, ProfileName, Profiles};
use crate::upower::{self, DEVICE, UPOWER, UPOWER_PATH};
use crate::view::{
    BatteryLow, LeaseProfile, PowerBatteryAlert, PowerView, ReleaseProfile, SetProfile,
};
use crate::warning::Warnings;

/// The names of the daemons: UPower, and the power profiles daemon under its two names.
const NAMES: [Name; 3] = [
    Name::Exact(UPOWER),
    Name::Exact(Api::Current.name()),
    Name::Exact(Api::Legacy.name()),
];

/// Where the service finds its backends. Explicit, so that a test can't reach the real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the bus UPower and the power profiles daemon are on, the system bus.
    pub system_bus: String,
    /// The directory the profile lease is saved in (`power-profile.json`), usually
    /// [`atria_lease::leases_dir`]; `None` keeps a lease for this run only.
    pub leases: Option<PathBuf>,
}

impl Backends {
    /// The machine's own: the system bus at `$DBUS_SYSTEM_BUS_ADDRESS` or, where that's unset, the
    /// standard address.
    pub fn system() -> Self {
        Self {
            system_bus: atria_dbus::system_bus_address(),
            leases: atria_lease::leases_dir(|name| std::env::var_os(name)),
        }
    }
}

/// A profile change that waits its turn.
#[derive(Debug)]
enum Queued {
    /// [`SetProfile`].
    Set(ProfileName),
    /// [`LeaseProfile`].
    Lease {
        profile: ProfileName,
        duration: Option<Duration>,
    },
    /// [`ReleaseProfile`].
    Release,
}

/// What a profile write was for.
#[derive(Debug)]
enum After {
    /// [`SetProfile`]: the lease ends without restoring.
    Set,
    /// [`LeaseProfile`]: the lease is taken over the profile `current`, which was in effect when
    /// the write began.
    Lease {
        current: ProfileName,
        profile: ProfileName,
        duration: Option<Duration>,
    },
    /// The end of a lease: it is dropped once the profile is read again.
    Restore,
}

/// A profile write that has ended.
#[derive(Debug)]
struct Written {
    /// Whether the daemon took the profile.
    accepted: bool,
    then: After,
}

/// The power service.
///
/// A run connects to the system bus, follows the owners of the daemons' names, starts UPower
/// through D-Bus activation where it's installed but not running, and reads every daemon that's on
/// the bus. Then it reads again what each daemon's signals name, follows a daemon that leaves,
/// restarts, or appears, and sets the profile. The power profiles daemon is never started: it
/// conflicts with other power managers (TLP, auto-cpufreq), so one the user stopped stays stopped.
///
/// Fails with:
///
/// - [`Error::NotRunning`] when neither daemon is on the bus at the start, and [`Error::Left`]
///   when the last of them leaves: [`Recovery::Unavailable`](atria_core::Recovery), until
///   either name has an owner again;
/// - every other error, such as a bus that can't be reached or closes the connection:
///   [`Recovery::Retry`](atria_core::Recovery).
pub struct Power {
    bus: Bus,
    owners: Owners,
    mirror: Mirror,
    followed: Followed,
    store: Option<Store>,
    lease: Option<Lease<ProfileName>>,
    /// Which wanted levels have been warned about in this run.
    warnings: Warnings,
    /// Whether a profile write is in flight: the next change starts when it has ended, so that
    /// writes and leases take effect in the order they came.
    writing: bool,
    /// The profile changes that wait for the write in flight.
    queued: VecDeque<Queued>,
}

impl std::fmt::Debug for Power {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Power")
            .field("followed", &self.followed)
            .finish_non_exhaustive()
    }
}

impl Service for Power {
    const NAME: &'static str = "power";
    type Config = Backends;
    type State = PowerState;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<PowerView>()
            .action(Self::set_profile)
            .action(Self::lease_profile)
            .action(Self::release_profile)
            .activity::<PowerBatteryAlert>()
            .event::<BatteryLow>();
    }

    async fn start(backends: &Backends, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let bus = Bus::connect(&backends.system_bus)
            .await
            .map_err(Error::Bus)?;
        let mut owners = Owners::follow(&bus, &NAMES).await.map_err(Error::Bus)?;
        if owners.owner(UPOWER).is_none() && activate(&bus, UPOWER, UPOWER_PATH).await {
            // the bus names the new owner before it answers the call that started it, but the
            // snapshot reads that later
            owners = Owners::follow(&bus, &NAMES).await.map_err(Error::Bus)?;
        }
        if owners.owners().next().is_none() {
            return Err(Error::NotRunning);
        }
        let store = backends
            .leases
            .as_deref()
            .map(|dir| Store::new(dir, "power-profile"));
        let lease = match &store {
            Some(store) => store.load().await,
            None => None,
        };
        let mut power = Self {
            mirror: Mirror::new(&bus),
            bus,
            owners,
            followed: Followed::default(),
            store,
            lease,
            warnings: Warnings::default(),
            writing: false,
            queued: VecDeque::new(),
        };
        power.follow().await?;
        power.settle_lease(ctx).await;
        // the first warning is the held alert's, which reads the levels as they are then
        ctx.publish(state(&power.mirror, &power.followed, power.lease.as_ref()));
        Ok(power)
    }

    /// The owners of the daemons' names and the mirror, always; the lease's end while one is
    /// due; the battery alert while an element is placed.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("owners", |power| &mut power.owners, Self::owners_moved)
            .events("mirror", |power| &mut power.mirror, Self::mirror_changed)
            .at_wall("lease", self.lease_end(), Self::lease_due);
        if let Some(alert) = needs.placed::<PowerBatteryAlert>() {
            work.hold_with(
                "battery-alert",
                alert.clone(),
                Self::alert_placed,
                Self::alert_gone,
            );
        }
        work
    }

    fn retry_when(backends: &Backends, _cause: &Error) -> RetryWhen {
        any_bus_name(&backends.system_bus, &NAMES)
    }
}

impl Power {
    /// A newer `SetProfile` replaces one that waits for the write in flight, so the profile ends
    /// at the last value.
    async fn set_profile(&mut self, SetProfile { profile }: SetProfile, ctx: &mut Ctx<Self>) {
        if matches!(self.queued.back(), Some(Queued::Set(_))) {
            self.queued.pop_back();
        }
        self.queued.push_back(Queued::Set(ProfileName(profile)));
        self.advance(ctx).await;
        self.publish(ctx);
    }

    async fn lease_profile(
        &mut self,
        LeaseProfile { profile, duration }: LeaseProfile,
        ctx: &mut Ctx<Self>,
    ) {
        self.queued.push_back(Queued::Lease {
            profile: ProfileName(profile),
            duration: (!duration.is_zero()).then_some(duration),
        });
        self.advance(ctx).await;
        self.publish(ctx);
    }

    async fn release_profile(&mut self, _: ReleaseProfile, ctx: &mut Ctx<Self>) {
        self.queued.push_back(Queued::Release);
        self.advance(ctx).await;
        self.publish(ctx);
    }

    /// Publishes the state, then warns when the battery fell below a wanted level.
    fn publish(&mut self, ctx: &mut Ctx<Self>) {
        ctx.publish(state(&self.mirror, &self.followed, self.lease.as_ref()));
        self.warn(ctx);
    }

    /// Emits the lowest level the placed elements want that the published battery fell below,
    /// if it did.
    fn warn(&mut self, ctx: &mut Ctx<Self>) {
        let Some(alert) = ctx.needs().placed::<PowerBatteryAlert>() else {
            return;
        };
        let battery = ctx
            .published()
            .batteries
            .as_ref()
            .and_then(|batteries| batteries.summary.as_ref());
        if let Some(level) = self.warnings.update(&alert.levels, battery) {
            ctx.emit(BatteryLow { level });
        }
    }

    /// An element is placed, or the levels changed: the first reading of a run, and a level first
    /// wanted, find the battery already below it and warn once.
    fn alert_placed(&mut self, _alert: &PowerBatteryAlert, ctx: &mut Ctx<Self>) {
        self.warn(ctx);
    }

    /// No element is placed: a level wanted again warns anew.
    fn alert_gone(&mut self, _ctx: &mut Ctx<Self>) {
        self.warnings = Warnings::default();
    }

    /// When the lease's end is to be waited for: while a daemon is there and no write is out,
    /// since `settle_lease` leaves an end that has come until then, and an end that stays due
    /// would wake the actor at once, again and again. From the state alone: `work` reads no
    /// clock.
    fn lease_end(&self) -> Option<SystemTime> {
        if self.writing || self.lease.is_none() {
            return None;
        }
        lease_deadline(self.active().as_ref(), self.lease.as_ref())
    }

    /// The lease's timer fired: its end has come.
    async fn lease_due(&mut self, ctx: &mut Ctx<Self>) {
        self.settle_lease(ctx).await;
        self.publish(ctx);
    }

    async fn owners_moved(
        &mut self,
        moved: Result<std::collections::BTreeSet<String>, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        moved.map_err(Error::Bus)?;
        if self.owners.owners().next().is_none() {
            return Err(Error::Left);
        }
        self.follow().await?;
        self.settle_lease(ctx).await;
        self.publish(ctx);
        Ok(())
    }

    async fn mirror_changed(
        &mut self,
        changes: Result<Changes, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        self.absorb(changes.map_err(Error::Bus)?).await?;
        self.settle_lease(ctx).await;
        self.publish(ctx);
        Ok(())
    }

    /// The profile in effect, as last read from the daemon.
    fn active(&self) -> Option<ProfileName> {
        Some(self.profiles()?.active)
    }

    fn profiles(&self) -> Option<Profiles> {
        let link = self.followed.profiles.as_ref()?;
        profiles::read(&self.mirror, link.owner.inner(), link.api)
    }

    async fn save_lease(&self) {
        if let Some(store) = &self.store {
            store.save(self.lease.clone()).await;
        }
    }

    /// Follows the daemons to their current owners: a daemon whose owner changed is dropped from
    /// the mirror and read anew from the new owner.
    async fn follow(&mut self) -> Result<(), Error> {
        let upower = self.owners.owner(UPOWER).cloned();
        if self.followed.upower.as_ref().map(|link| &link.owner) != upower.as_ref() {
            if let Some(old) = self.followed.upower.take() {
                self.mirror.forget(old.owner.inner());
            }
            if let Some(owner) = upower {
                debug!(%owner, "following UPower");
                self.mirror
                    .track(
                        owner.inner(),
                        &zbus::ObjectPath::from_static_str_unchecked(UPOWER_PATH),
                        UPOWER,
                    )
                    .await
                    .map_err(Error::Bus)?;
                self.followed.upower = Some(UPowerLink::new(owner));
                self.sync_upower().await?;
            }
        }
        let wanted = [Api::Current, Api::Legacy].into_iter().find_map(|api| {
            self.owners.owner(api.name()).map(|owner| ProfilesLink {
                owner: owner.clone(),
                api,
            })
        });
        if self.followed.profiles != wanted {
            if let Some(old) = self.followed.profiles.take() {
                if wanted.as_ref().map(|link| &link.owner) == Some(&old.owner) {
                    self.mirror
                        .untrack(old.owner.inner(), &old.api.object(), old.api.name());
                } else {
                    self.mirror.forget(old.owner.inner());
                }
            }
            if let Some(link) = wanted {
                debug!(owner = %link.owner, name = link.api.name(), "following the power profiles daemon");
                self.mirror
                    .track(link.owner.inner(), &link.api.object(), link.api.name())
                    .await
                    .map_err(Error::Bus)?;
                self.followed.profiles = Some(link);
            }
        }
        self.settle().await
    }

    /// Names UPower's display device and devices to the mirror, and stops following those that
    /// went. What UPower answers with an error, or not in time, is left out and read again at
    /// the next change the mirror reports; a broken connection ends the run.
    async fn sync_upower(&mut self) -> Result<(), Error> {
        let Some(link) = &mut self.followed.upower else {
            return Ok(());
        };
        let connection = self.bus.connection();
        let owner = link.owner.clone();
        if link.display.is_none() {
            link.display = answer(
                upower::display_device(connection, owner.inner()).await,
                "the display device",
            )?;
            // followed before the list, so its changes ask for a list that failed again
            if let Some(display) = &link.display {
                self.mirror
                    .track(owner.inner(), display, DEVICE)
                    .await
                    .map_err(Error::Bus)?;
            }
        }
        let listed = answer(
            upower::devices(connection, owner.inner()).await,
            "the devices",
        )?;
        let Some(listed) = listed else {
            return Ok(());
        };
        let object = |path: &upower::Path| OwnedObjectPath::from(path.clone());
        let manager = zbus::ObjectPath::from_static_str_unchecked(UPOWER_PATH);
        let wanted: Vec<(OwnedObjectPath, &'static str)> = [(object(&manager), UPOWER)]
            .into_iter()
            .chain(link.display.iter().map(|path| (object(path), DEVICE)))
            .chain(listed.iter().map(|path| (object(path), DEVICE)))
            .collect();
        self.mirror
            .retain(owner.inner(), wanted)
            .await
            .map_err(Error::Bus)?;
        link.listed = true;
        Ok(())
    }

    /// Waits until the reads in flight are in, and answers the signals the mirror hands back: a
    /// device that came or went makes UPower's list be read again.
    async fn settle(&mut self) -> Result<(), Error> {
        loop {
            let changes = self.mirror.settle().await.map_err(Error::Bus)?;
            if !self.wants_devices(&changes) {
                return Ok(());
            }
            self.sync_upower().await?;
        }
    }

    /// Whether the changes say UPower's list of devices changed.
    fn wants_devices(&self, changes: &Changes) -> bool {
        self.followed.upower.is_some() && changes.signals.iter().any(upower::is_device_signal)
    }

    /// Takes the changes the mirror reports: the objects are in the mirror already, the signals
    /// are answered, and the reads they start are waited for. UPower's names and list are asked
    /// again while one is missing.
    async fn absorb(&mut self, changes: Changes) -> Result<(), Error> {
        let incomplete = self
            .followed
            .upower
            .as_ref()
            .is_some_and(|link| link.display.is_none() || !link.listed);
        if incomplete || self.wants_devices(&changes) {
            self.sync_upower().await?;
        }
        self.settle().await
    }

    /// Starts writing `profile` on a call of its own, if the daemon offers it, and returns whether
    /// it did. Only called with no write in flight; the write ends in `written`.
    fn write_profile(&mut self, profile: ProfileName, then: After, ctx: &mut Ctx<Self>) -> bool {
        let (Some(link), Some(read)) = (&self.followed.profiles, self.profiles()) else {
            warn!(%profile, "no power profiles daemon, dropped a profile change");
            return false;
        };
        if !read.available.contains(&profile) {
            warn!(%profile, "not a profile the daemon offers, dropped a profile change");
            return false;
        }
        debug!(%profile, "setting the power profile");
        let connection = self.bus.connection().clone();
        let owner = link.owner.clone();
        let api = link.api;
        self.writing = true;
        ctx.spawn(
            async move {
                let set = profiles::set(&connection, owner.inner(), api, &profile).await;
                if let Err(error) = &set {
                    warn!(%profile, error = error_chain(error), "the power profiles daemon refused the profile");
                }
                Written {
                    accepted: set.is_ok(),
                    then,
                }
            },
            Self::written,
        );
        true
    }

    /// Reads the profiles again, so a decision about the lease sees what was just written and
    /// not what the daemon's signal is still on its way to say.
    async fn reread(&mut self) -> Result<(), Error> {
        if let Some(link) = &self.followed.profiles {
            self.mirror
                .refresh(link.owner.inner(), &link.api.object(), link.api.name());
            self.settle().await?;
        }
        Ok(())
    }

    /// Starts the queued profile changes until one has a write in flight.
    async fn advance(&mut self, ctx: &mut Ctx<Self>) {
        while !self.writing {
            let Some(queued) = self.queued.pop_front() else {
                return;
            };
            match queued {
                Queued::Set(profile) => {
                    self.write_profile(profile, After::Set, ctx);
                }
                Queued::Lease { profile, duration } => {
                    let Some(current) = self.active() else {
                        warn!(%profile, "no power profiles daemon, dropped a profile lease");
                        continue;
                    };
                    let then = After::Lease {
                        current,
                        profile: profile.clone(),
                        duration,
                    };
                    self.write_profile(profile, then, ctx);
                }
                Queued::Release => self.end_lease(ctx).await,
            }
        }
    }

    /// Takes what a profile write came to: the profile is read again, then the lease follows.
    async fn written(&mut self, written: Written, ctx: &mut Ctx<Self>) -> Result<(), Error> {
        let Written { accepted, then } = written;
        self.writing = false;
        match then {
            After::Set => {
                if accepted {
                    self.reread().await?;
                    if self.lease.take().is_some() {
                        debug!("the profile was set: the lease ends");
                        self.save_lease().await;
                    }
                }
            }
            After::Lease {
                current,
                profile,
                duration,
            } => {
                if accepted {
                    self.reread().await?;
                    let ends_at = atria_lease::ends_at(SystemTime::now(), duration);
                    self.lease = Some(Lease::take(self.lease.take(), &current, profile, ends_at));
                    self.save_lease().await;
                }
            }
            After::Restore => {
                self.reread().await?;
                self.lease = None;
                self.save_lease().await;
            }
        }
        self.advance(ctx).await;
        self.settle_lease(ctx).await;
        self.publish(ctx);
        Ok(())
    }

    /// Ends the lease: puts back the profile it found if the profile is still the one it set,
    /// and drops it either way. Without a daemon the lease stays, ended, until one is there.
    async fn end_lease(&mut self, ctx: &mut Ctx<Self>) {
        let Some(current) = self.active() else {
            // without a daemon the release waits for one: `settle_lease` sees to it then
            if let Some(lease) = &mut self.lease {
                lease.end_by(SystemTime::now());
                self.save_lease().await;
            }
            return;
        };
        let Some(lease) = self.lease.clone() else {
            return;
        };
        if let Some(restore) = lease.end(&current)
            && restore != current
        {
            debug!(profile = %restore, "ending the lease: putting the profile back");
            if self.write_profile(restore, After::Restore, ctx) {
                // the lease is dropped when the write has ended
                return;
            }
        }
        self.lease = None;
        self.save_lease().await;
    }

    /// Applies the lease's rules to the profile as it reads now: a profile that isn't the one
    /// the lease set was changed by someone else, which ends the lease and leaves the profile
    /// alone; an end that has come restores the profile. Waits while no daemon is there, and
    /// while a write is out, whose end decides.
    async fn settle_lease(&mut self, ctx: &mut Ctx<Self>) {
        if self.writing {
            return;
        }
        let (Some(lease), Some(active)) = (&self.lease, self.active()) else {
            return;
        };
        if !lease.owns(&active) {
            debug!(profile = %active, "the profile was changed by someone else: the lease ends");
            self.lease = None;
            self.save_lease().await;
        } else if lease.expired(SystemTime::now()) {
            self.end_lease(ctx).await;
        }
    }
}

/// When the lease's end is to be waited for: never without a daemon.
fn lease_deadline(
    active: Option<&ProfileName>,
    lease: Option<&Lease<ProfileName>>,
) -> Option<SystemTime> {
    active?;
    lease?.ends_at()
}

/// The value of a read, or `None` when the daemon answered with an error, has left or was too
/// slow, which is logged. A broken connection is the run's error.
fn answer<T>(read: zbus::Result<T>, what: &str) -> Result<Option<T>, Error> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(error) if atria_dbus::broken(&error) => {
            Err(Error::Bus(atria_dbus::Error::Read(Box::new(error))))
        }
        Err(error) => {
            debug!(
                error = error_chain(&error),
                "{what} didn't read, left out until the next change"
            );
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::io;
    use std::sync::Arc;

    use atria_core::actor::Needs;
    use atria_headless_fakes::power::{Names, PowerProfiles};
    use atria_test_support::PrivateBus;

    use super::*;
    use crate::state::{Batteries, Charge, ChargeState};

    async fn started(bus: &PrivateBus) -> (Power, Ctx<Power>) {
        let backends = Backends {
            system_bus: bus.address.clone(),
            leases: None,
        };
        let mut ctx = Ctx::detached();
        let power = Power::start(&backends, &mut ctx).await.unwrap();
        (power, ctx)
    }

    #[tokio::test]
    async fn a_handler_is_a_method_and_its_calls_settle_into_the_ctx() {
        let bus = PrivateBus::start();
        let (_daemon, mut sets) = PowerProfiles::start(&bus.address, Names::Both, "balanced")
            .await
            .unwrap();
        let (mut power, mut ctx) = started(&bus).await;
        assert_eq!(
            ctx.published()
                .profiles
                .as_ref()
                .map(|p| p.active.0.as_str()),
            Some("balanced")
        );

        power
            .lease_profile(
                LeaseProfile {
                    profile: "performance".into(),
                    duration: Duration::from_hours(1),
                },
                &mut ctx,
            )
            .await;
        assert!(power.writing, "the write is out");
        Ctx::settle(&mut power, &mut ctx).await.unwrap();
        assert_eq!(
            sets.recv().await.map(|set| set.profile),
            Some("performance".into())
        );
        assert!(!power.writing);
        let published = ctx.published();
        assert_eq!(
            published.profiles.as_ref().map(|p| p.active.0.as_str()),
            Some("performance")
        );
        assert!(published.profile_lease.is_some());
    }

    #[tokio::test]
    async fn the_battery_alert_emits_for_a_battery_already_below_a_level() {
        let bus = PrivateBus::start();
        let (_daemon, _sets) = PowerProfiles::start(&bus.address, Names::Both, "balanced")
            .await
            .unwrap();
        let (mut power, mut ctx) = started(&bus).await;
        let charge = |percentage, state| Charge {
            percentage,
            state,
            time_to_empty: None,
            time_to_full: None,
            energy_rate: 0.0,
            energy: 0.0,
            energy_full: 0.0,
            health: 0.0,
            icon_name: String::new(),
            warning_level: crate::state::WarningLevel::None,
        };
        ctx.publish(PowerState {
            batteries: Some(Batteries {
                on_battery: true,
                summary: Some(charge(15.0, ChargeState::Discharging)),
                devices: Vec::new(),
            }),
            ..PowerState::default()
        });
        let alert = PowerBatteryAlert {
            levels: vec![0.2, 0.1],
        };
        // the hooks read the levels from the needs, as every handler can
        ctx.set_needs(&Needs::default().place(alert.clone()));
        power.alert_placed(&alert, &mut ctx);
        let lows: Vec<f64> = ctx.emitted::<BatteryLow>().map(|low| low.level).collect();
        assert_eq!(lows, [0.2]);
        power.alert_placed(&alert, &mut ctx);
        assert_eq!(ctx.emitted::<BatteryLow>().count(), 1, "once");
        // the element goes: nothing is remembered, and a new one warns anew
        power.alert_gone(&mut ctx);
        power.alert_placed(&alert, &mut ctx);
        assert_eq!(ctx.emitted::<BatteryLow>().count(), 2);
        // without a placed element, a publish warns about nothing
        ctx.set_needs(&Needs::default());
        power.alert_gone(&mut ctx);
        power.publish(&mut ctx);
        assert_eq!(ctx.emitted::<BatteryLow>().count(), 2);
    }

    #[tokio::test]
    async fn work_waits_for_the_lease_end_the_state_holds_without_a_clock() {
        let bus = PrivateBus::start();
        let (_daemon, _sets) = PowerProfiles::start(&bus.address, Names::Both, "balanced")
            .await
            .unwrap();
        let (mut power, _ctx) = started(&bus).await;
        let balanced = ProfileName("balanced".into());
        let end = SystemTime::UNIX_EPOCH + Duration::from_secs(1_794_146_730);
        // a lease that no handler scheduled: the work follows the state it finds
        power.lease = Some(Lease::take(
            None,
            &balanced,
            ProfileName("performance".into()),
            Some(end),
        ));
        assert_eq!(
            power.work(&Needs::default()).described(),
            ["owners", "mirror", "lease(at)"]
        );
        assert_eq!(power.lease_end(), Some(end));
        power.writing = true;
        assert_eq!(power.lease_end(), None, "a write that is out decides first");
        power.writing = false;
        power.lease = None;
        assert_eq!(
            power.work(&Needs::default()).described(),
            ["owners", "mirror"]
        );
    }

    #[tokio::test]
    async fn work_is_a_table_of_needs_and_state() {
        let bus = PrivateBus::start();
        let (_daemon, _sets) = PowerProfiles::start(&bus.address, Names::Both, "balanced")
            .await
            .unwrap();
        let (mut power, mut ctx) = started(&bus).await;
        let alerting = |levels: &[f64]| {
            Needs::default().place(PowerBatteryAlert {
                levels: levels.to_vec(),
            })
        };
        // at rest: only what follows the backends
        assert_eq!(
            power.work(&Needs::default()).described(),
            ["owners", "mirror"]
        );
        assert_eq!(
            power.work(&alerting(&[0.2])).described(),
            [
                "owners",
                "mirror",
                "battery-alert[()](held, PowerBatteryAlert { levels: [0.2] })"
            ]
        );
        // a lease with an end brings its timer, and ending the lease takes it away
        power
            .lease_profile(
                LeaseProfile {
                    profile: "performance".into(),
                    duration: Duration::from_hours(1),
                },
                &mut ctx,
            )
            .await;
        Ctx::settle(&mut power, &mut ctx).await.unwrap();
        assert_eq!(
            power.work(&Needs::default()).described(),
            ["owners", "mirror", "lease(at)"]
        );
        power.release_profile(ReleaseProfile, &mut ctx).await;
        Ctx::settle(&mut power, &mut ctx).await.unwrap();
        assert_eq!(
            power.work(&Needs::default()).described(),
            ["owners", "mirror"]
        );
    }

    #[test]
    fn a_daemon_that_is_slow_or_refuses_is_left_out_and_a_broken_connection_is_not() {
        let io_error = |kind| zbus::Error::InputOutput(Arc::new(io::Error::from(kind)));
        assert_matches!(
            answer::<()>(Err(io_error(io::ErrorKind::TimedOut)), "x"),
            Ok(None)
        );
        assert_matches!(
            answer::<()>(Err(zbus::Error::Failure("busy".into())), "x"),
            Ok(None)
        );
        assert_matches!(
            answer::<()>(Err(io_error(io::ErrorKind::BrokenPipe)), "x"),
            Err(Error::Bus(_))
        );
        assert_matches!(answer(Ok(1), "x"), Ok(Some(1)));
    }

    #[test]
    fn a_lease_end_is_waited_for_only_while_a_daemon_is_there() {
        let balanced = ProfileName("balanced".into());
        let end = SystemTime::UNIX_EPOCH;
        let lease = Lease::take(
            None,
            &balanced,
            ProfileName("performance".into()),
            Some(end),
        );
        assert_eq!(lease_deadline(Some(&balanced), Some(&lease)), Some(end));
        assert_eq!(lease_deadline(None, Some(&lease)), None);
        assert_eq!(lease_deadline(Some(&balanced), None), None);
    }
}
