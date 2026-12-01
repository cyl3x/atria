//! [`any_bus_name`] and [`every_bus_name`] against a private bus.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::time::Duration;

use atria_dbus::{Name, any_bus_name, every_bus_name};
use atria_test_support::PrivateBus;
use tokio::task::LocalSet;
use tokio::time::{sleep, timeout};
use zbus::Connection;

const FIRST: Name = Name::Exact("org.atria.RetryFirst");
const SECOND: Name = Name::Exact("org.atria.RetrySecond");
const SOON: Duration = Duration::from_millis(300);
const PATIENCE: Duration = Duration::from_secs(10);

async fn owner_of(bus: &PrivateBus, name: &str) -> Connection {
    zbus::connection::Builder::address(bus.address.as_str())
        .name(name.to_owned())
        .build()
        .await
        .unwrap()
}

#[tokio::test]
async fn any_bus_name_resolves_when_one_of_the_names_appears() {
    LocalSet::new()
        .run_until(async {
            let bus = PrivateBus::start();
            let wait = any_bus_name(&bus.address, &[FIRST, SECOND])
                .into_wait()
                .unwrap();
            let waiting = tokio::task::spawn_local(wait);
            sleep(SOON).await;
            assert!(!waiting.is_finished());
            let _owner = owner_of(&bus, "org.atria.RetrySecond").await;
            timeout(PATIENCE, waiting).await.unwrap().unwrap().unwrap();
        })
        .await;
}

#[tokio::test]
async fn any_bus_name_resolves_at_once_when_a_name_is_owned() {
    LocalSet::new()
        .run_until(async {
            let bus = PrivateBus::start();
            let _owner = owner_of(&bus, "org.atria.RetryFirst").await;
            let wait = any_bus_name(&bus.address, &[FIRST]).into_wait().unwrap();
            timeout(PATIENCE, wait).await.unwrap().unwrap();
        })
        .await;
}

#[tokio::test]
async fn every_bus_name_waits_for_all_of_them() {
    LocalSet::new()
        .run_until(async {
            let bus = PrivateBus::start();
            let wait = every_bus_name(&bus.address, &[FIRST, SECOND])
                .into_wait()
                .unwrap();
            let waiting = tokio::task::spawn_local(wait);
            let _first = owner_of(&bus, "org.atria.RetryFirst").await;
            sleep(SOON).await;
            assert!(!waiting.is_finished(), "one of two names is not enough");
            let _second = owner_of(&bus, "org.atria.RetrySecond").await;
            timeout(PATIENCE, waiting).await.unwrap().unwrap().unwrap();
        })
        .await;
}
