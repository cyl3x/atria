//! The [`Appearance`] service: the portal's colour scheme, and its changes.

use atria_core::actor::{Ctx, Needs, PollNext, RetryWhen, Service, Surface, Work};
use atria_dbus::{Bus, Name, Owners, any_bus_name};
use futures_core::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};
use tracing::debug;
use zbus::names::OwnedUniqueName;
use zbus::proxy::CacheProperties;

use crate::Error;
use crate::portal::{
    COLOR_SCHEME, NAME, NAMESPACE, SettingChanged, SettingChangedStream, SettingsProxy,
    scheme_number,
};
use crate::state::{AppearanceView, ColorScheme};

/// Where the service finds its backend. Explicit, so that a test can't reach the real one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The D-Bus address of the session bus, which the settings portal is on.
    pub session_bus: String,
}

impl Backends {
    /// The machine's own: the session bus at `$DBUS_SESSION_BUS_ADDRESS` or, where that's unset,
    /// the standard address.
    #[must_use]
    pub fn session() -> Self {
        Self {
            session_bus: atria_dbus::session_bus_address(),
        }
    }
}

/// The portal's error name for a key none of its backends has.
const NOT_FOUND: &str = "org.freedesktop.portal.Error.NotFound";

/// Whether the portal says it has no colour scheme: the key is unknown, or there is no Settings
/// interface to ask. The specification counts either as no preference.
fn has_none(error: &zbus::Error) -> bool {
    use zbus::fdo::Error as Fdo;
    match error {
        zbus::Error::MethodError(name, ..) => name.as_str() == NOT_FOUND,
        zbus::Error::FDO(error) => matches!(
            **error,
            Fdo::UnknownMethod(_) | Fdo::UnknownInterface(_) | Fdo::UnknownObject(_)
        ),
        _ => false,
    }
}

/// Reads the colour scheme: `ReadOne`, and `Read` where the portal doesn't have that.
async fn read(settings: &SettingsProxy<'_>) -> zbus::Result<ColorScheme> {
    let value = match settings.read_one(NAMESPACE, COLOR_SCHEME).await {
        Err(zbus::Error::FDO(error)) if matches!(*error, zbus::fdo::Error::UnknownMethod(_)) => {
            settings.read(NAMESPACE, COLOR_SCHEME).await
        }
        other => other,
    };
    match value {
        Ok(value) => scheme_number(&value)
            .map(ColorScheme::from_portal)
            .ok_or_else(|| zbus::Error::Failure("the colour scheme is not a number".to_owned())),
        Err(error) if has_none(&error) => Ok(ColorScheme::NoPreference),
        Err(error) => Err(error),
    }
}

fn portal_error(source: zbus::Error) -> Error {
    Error::Portal(source.into())
}

/// The appearance service. A run subscribes to the portal's `SettingChanged` for the colour
/// scheme, reads it and publishes it, then publishes each change and, when the portal restarts,
/// reads it again. Fails with:
///
/// - [`Error::Portal`], when the bus or the portal can't be asked or answers something that isn't
///   a colour scheme: [`Recovery::Unavailable`](atria_core::Recovery) where the portal isn't
///   there, [`Recovery::Retry`](atria_core::Recovery) otherwise;
/// - [`Error::Watch`], when following the portal's name fails:
///   [`Recovery::Retry`](atria_core::Recovery).
#[derive(Debug)]
pub struct Appearance {
    settings: SettingsProxy<'static>,
    changes: SettingChangedStream,
    owners: Owners,
    owner: Option<OwnedUniqueName>,
}

impl Service for Appearance {
    const NAME: &'static str = "appearance";
    type Config = Backends;
    type State = ColorScheme;
    type Error = Error;

    fn surface(surface: &mut Surface<Self>) {
        surface.global::<AppearanceView>();
    }

    async fn start(backends: &Backends, ctx: &mut Ctx<Self>) -> Result<Self, Error> {
        let bus = Bus::connect(&backends.session_bus)
            .await
            .map_err(|source| Error::Portal(source.into()))?;
        let settings = SettingsProxy::builder(bus.connection())
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(portal_error)?;
        // both before the read, so a change or a restart between the two is not lost
        let changes = settings
            .receive_setting_changed_with_args(&[(0, NAMESPACE), (1, COLOR_SCHEME)])
            .await
            .map_err(portal_error)?;
        let owners = Owners::follow(&bus, &[Name::Exact(NAME)])
            .await
            .map_err(|source| Error::Watch(source.into()))?;
        let scheme = read(&settings).await.map_err(portal_error)?;
        debug!(?scheme, "the portal answered");
        ctx.publish(scheme);
        let owner = owners.owner(NAME).cloned();
        Ok(Self {
            settings,
            changes,
            owners,
            owner,
        })
    }

    /// The portal's signal and its owner, always: they are what keeps the scheme right.
    fn work(&self, _needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events(
            "changes",
            |appearance| &mut appearance.changes,
            Self::changed,
        )
        .events(
            "owners",
            |appearance| &mut appearance.owners,
            Self::owner_moved,
        );
        work
    }

    fn retry_when(backends: &Backends, _cause: &Error) -> RetryWhen {
        any_bus_name(&backends.session_bus, &[Name::Exact(NAME)])
    }
}

/// `None` is the stream ended, which the handler takes as an item.
impl PollNext for SettingChangedStream {
    type Item = Option<SettingChanged>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Stream::poll_next(Pin::new(self), cx).map(Some)
    }
}

impl Appearance {
    /// A change of the colour scheme; the stream ends only with the connection.
    async fn changed(
        &mut self,
        signal: Option<SettingChanged>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        let Some(signal) = signal else {
            return Err(Error::Portal("the portal's signal stream ended".into()));
        };
        let value = signal
            .args()
            .ok()
            .and_then(|args| scheme_number(&args.value));
        let scheme = if let Some(number) = value {
            ColorScheme::from_portal(number)
        } else {
            // a change that isn't a number: ask again
            read(&self.settings).await.map_err(portal_error)?
        };
        debug!(?scheme, "the colour scheme changed");
        ctx.publish(scheme);
        Ok(())
    }

    /// A new owner of the portal's name has not sent the current value: ask it. Without an owner
    /// the last scheme stays.
    async fn owner_moved(
        &mut self,
        moved: Result<std::collections::BTreeSet<String>, atria_dbus::Error>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), Error> {
        moved.map_err(|source| Error::Watch(source.into()))?;
        let owner = self.owners.owner(NAME).cloned();
        if owner == self.owner {
            return Ok(());
        }
        self.owner = owner;
        if self.owner.is_some() {
            let scheme = read(&self.settings).await.map_err(portal_error)?;
            debug!(?scheme, "the portal restarted and answered");
            ctx.publish(scheme);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::actor::Needs;
    use atria_core::definition::{Service as _, check_generated};
    use atria_test_support::PrivateBus;

    use super::*;

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Appearance::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_portal_with_no_settings_interface_has_no_scheme() {
        let fdo = |error| zbus::Error::FDO(Box::new(error));
        assert!(has_none(&fdo(zbus::fdo::Error::UnknownMethod("x".into()))));
        assert!(has_none(&fdo(zbus::fdo::Error::UnknownInterface(
            "x".into()
        ))));
        assert!(!has_none(&fdo(zbus::fdo::Error::NoReply("x".into()))));
        assert!(!has_none(&zbus::Error::Failure("x".into())));
    }

    struct Portal(u32);

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl Portal {
        fn read_one(&self, namespace: &str, key: &str) -> zbus::OwnedVariant {
            assert_eq!((namespace, key), (NAMESPACE, COLOR_SCHEME));
            zbus::Variant::U32(self.0).try_into().unwrap()
        }
    }

    async fn started(
        bus: &PrivateBus,
        scheme: u32,
    ) -> (zbus::Connection, Appearance, Ctx<Appearance>) {
        let portal = zbus::connection::Builder::address(bus.address.as_str())
            .name(NAME)
            .serve_at("/org/freedesktop/portal/desktop", Portal(scheme))
            .build()
            .await
            .unwrap();
        let backends = Backends {
            session_bus: bus.address.clone(),
        };
        let mut ctx = Ctx::detached();
        let appearance = Appearance::start(&backends, &mut ctx).await.unwrap();
        (portal, appearance, ctx)
    }

    #[tokio::test]
    async fn the_portals_signal_and_owner_are_followed_with_or_without_readers() {
        {
            let bus = PrivateBus::start();
            let (_portal, appearance, ctx) = started(&bus, 1).await;
            assert_eq!(*ctx.published(), ColorScheme::PreferDark);
            assert_eq!(
                appearance.work(&Needs::default()).described(),
                ["changes", "owners"]
            );
        }
    }

    #[tokio::test]
    async fn a_handler_is_a_method_that_publishes_into_the_ctx() {
        {
            let bus = PrivateBus::start();
            let (portal, mut appearance, mut ctx) = started(&bus, 1).await;
            // a new owner is asked, and nothing else is
            let moved = std::collections::BTreeSet::new();
            appearance.owner = None;
            appearance.owner_moved(Ok(moved), &mut ctx).await.unwrap();
            assert_eq!(*ctx.published(), ColorScheme::PreferDark);
            portal
                .object_server()
                .interface::<_, Portal>("/org/freedesktop/portal/desktop")
                .await
                .unwrap()
                .get_mut()
                .await
                .0 = 2;
            appearance.owner = None;
            appearance
                .owner_moved(Ok(std::collections::BTreeSet::new()), &mut ctx)
                .await
                .unwrap();
            assert_eq!(*ctx.published(), ColorScheme::PreferLight);
        }
    }
}
