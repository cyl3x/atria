//! The appearance service on the actor runtime, against a fake settings portal on a
//! private `dbus-daemon`: the colour scheme it reads (with `ReadOne`, and with `Read` on a portal
//! that has no `ReadOne`), a change signal, a signal about another setting, a portal with no
//! scheme or no Settings interface, a portal that restarts, and no portal. Nothing reaches the
//! session bus of the machine. Each test runs on a `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::time::Duration;

use atria_appearance::{Appearance, Backends, ColorScheme};
use atria_core::Availability;
use atria_test_support::{PrivateBus, until};
use tokio::task::LocalSet;
use tokio::time::timeout;
use zbus::object_server::SignalEmitter;
use zbus::{OwnedVariant, Variant};

const PATH: &str = "/org/freedesktop/portal/desktop";
const NAMESPACE: &str = "org.freedesktop.appearance";

/// The portal's settings interface with a colour scheme, which a version 1 portal answers through
/// `Read` only.
struct FakePortal {
    scheme: Option<u32>,
}

/// A version 1 portal: no `ReadOne`, so zbus answers `UnknownMethod` for it.
struct OldPortal(u32);

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl OldPortal {
    fn read(&self, namespace: &str, key: &str) -> OwnedVariant {
        assert_eq!((namespace, key), (NAMESPACE, "color-scheme"));
        Variant::Variant(Box::new(Variant::U32(self.0)))
            .try_into()
            .unwrap()
    }
}

/// The portal's own error for a key none of its backends has.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
enum PortalError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotFound(String),
}

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl FakePortal {
    #[expect(
        clippy::unwrap_in_result,
        clippy::panic_in_result_fn,
        reason = "a test fake: a wrong request is the test's failure"
    )]
    fn read_one(&self, namespace: &str, key: &str) -> Result<OwnedVariant, PortalError> {
        assert_eq!((namespace, key), (NAMESPACE, "color-scheme"));
        let scheme = self
            .scheme
            .ok_or_else(|| PortalError::NotFound("no such key".into()))?;
        Ok(Variant::U32(scheme).try_into().unwrap())
    }

    #[expect(
        clippy::unwrap_in_result,
        clippy::panic_in_result_fn,
        reason = "a test fake: a wrong request is the test's failure"
    )]
    fn read(&self, namespace: &str, key: &str) -> Result<OwnedVariant, PortalError> {
        assert_eq!((namespace, key), (NAMESPACE, "color-scheme"));
        let scheme = self
            .scheme
            .ok_or_else(|| PortalError::NotFound("no such key".into()))?;
        // the deprecated call wraps the value in a second variant
        Ok(Variant::Variant(Box::new(Variant::U32(scheme)))
            .try_into()
            .unwrap())
    }

    #[zbus(signal)]
    async fn setting_changed(
        emitter: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Variant<'_>,
    ) -> zbus::Result<()>;
}

struct Other;

#[zbus::interface(name = "org.example.Other")]
impl Other {
    fn nothing(&self) {}
}

async fn portal(bus: &PrivateBus, scheme: u32, has_read_one: bool) -> zbus::Connection {
    portal_with(bus, Some(scheme), has_read_one).await
}

async fn portal_with(
    bus: &PrivateBus,
    scheme: Option<u32>,
    has_read_one: bool,
) -> zbus::Connection {
    let builder = zbus::connection::Builder::address(bus.address.as_str())
        .name("org.freedesktop.portal.Desktop");
    let builder = if has_read_one {
        builder.serve_at(PATH, FakePortal { scheme })
    } else {
        builder.serve_at(PATH, OldPortal(scheme.unwrap()))
    };
    builder.build().await.unwrap()
}

async fn change(portal: &zbus::Connection, key: &str, scheme: u32) {
    let interface = portal
        .object_server()
        .interface::<_, FakePortal>(PATH)
        .await
        .unwrap();
    FakePortal::setting_changed(
        interface.signal_emitter(),
        NAMESPACE,
        key,
        Variant::Variant(Box::new(Variant::U32(scheme))),
    )
    .await
    .unwrap();
}

type Running = atria_test_support::Running<Appearance>;

fn start(bus: &PrivateBus) -> Running {
    Running::start(Backends {
        session_bus: bus.address.clone(),
    })
}

fn scheme(running: &Running) -> ColorScheme {
    *running.snapshot.borrow().value
}

/// Runs a test body on a `LocalSet`, where the actor runs.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

#[tokio::test]
async fn the_scheme_is_read_and_follows_the_portals_signal() {
    local!(async {
        let bus = PrivateBus::start();
        let portal = portal(&bus, 1, true).await;
        let mut running = start(&bus);
        running.until_available().await;
        assert_eq!(scheme(&running), ColorScheme::PreferDark);

        change(&portal, "color-scheme", 2).await;
        until(&mut running.snapshot, |s| **s == ColorScheme::PreferLight).await;
        change(&portal, "color-scheme", 0).await;
        until(&mut running.snapshot, |s| **s == ColorScheme::NoPreference).await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn another_setting_changing_leaves_the_scheme_alone() {
    local!(async {
        let bus = PrivateBus::start();
        let portal = portal(&bus, 1, true).await;
        let mut running = start(&bus);
        running.until_available().await;
        running.snapshot.borrow_and_update();

        change(&portal, "accent-color", 2).await;
        assert!(
            timeout(Duration::from_millis(500), running.snapshot.changed())
                .await
                .is_err(),
            "the state changed for a key that isn't the scheme"
        );
        assert_eq!(scheme(&running), ColorScheme::PreferDark);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_portal_without_read_one_is_read_with_read() {
    local!(async {
        let bus = PrivateBus::start();
        let _portal = portal(&bus, 2, false).await;
        let mut running = start(&bus);
        running.until_available().await;
        assert_eq!(scheme(&running), ColorScheme::PreferLight);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn without_a_portal_the_service_waits_for_one() {
    local!(async {
        let bus = PrivateBus::start();
        let mut running = start(&bus);
        running.until_unavailable().await;
        assert_eq!(scheme(&running), ColorScheme::default());

        let _portal = portal(&bus, 1, true).await;
        // watching the bus, not polling
        timeout(Duration::from_secs(2), running.until_available())
            .await
            .expect("the portal appeared, and the service didn't notice at once");
        assert_eq!(scheme(&running), ColorScheme::PreferDark);
        assert_eq!(*running.availability.borrow(), Availability::Available);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_portal_without_the_key_is_available_with_no_preference() {
    local!(async {
        let bus = PrivateBus::start();
        let _portal = portal_with(&bus, None, true).await;
        let mut running = start(&bus);
        timeout(Duration::from_secs(2), running.until_available())
            .await
            .expect("a portal with no colour scheme is still a portal that answered");
        assert_eq!(scheme(&running), ColorScheme::NoPreference);
        running.snapshot.borrow_and_update();
        assert!(
            timeout(Duration::from_millis(1_500), running.availability.changed())
                .await
                .is_err(),
            "the service restarted"
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_portal_without_the_settings_interface_has_no_preference_either() {
    local!(async {
        let bus = PrivateBus::start();
        // owns the name and the path, but serves another interface
        let _portal = zbus::connection::Builder::address(bus.address.as_str())
            .name("org.freedesktop.portal.Desktop")
            .serve_at(PATH, Other)
            .build()
            .await
            .unwrap();
        let mut running = start(&bus);
        timeout(Duration::from_secs(2), running.until_available())
            .await
            .expect("a portal with no Settings interface has no preference");
        assert_eq!(scheme(&running), ColorScheme::NoPreference);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_restarted_portal_is_asked_again() {
    local!(async {
        let bus = PrivateBus::start();
        let first = portal(&bus, 1, true).await;
        let mut running = start(&bus);
        running.until_available().await;
        assert_eq!(scheme(&running), ColorScheme::PreferDark);

        // the new portal sends no signal for the value it starts with
        drop(first);
        let _second = portal(&bus, 2, true).await;
        until(&mut running.snapshot, |s| **s == ColorScheme::PreferLight).await;
        running.shutdown().await;
    });
}
