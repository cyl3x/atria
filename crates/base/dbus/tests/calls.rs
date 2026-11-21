//! A call with `NO_AUTO_START` against a private `dbus-daemon`: it is answered, it gives up on a
//! peer that never answers, and it doesn't start a service nobody runs. Nothing reaches the real
//! buses.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::time::Duration;

use atria_dbus::{Bus, call_no_autostart, timed_out};
use tokio::time::timeout;
use zbus::{ObjectPath, interface};

mod common;
use atria_test_support::PrivateBus;
use common::{PATIENCE, serve, unique};

const NAME: &str = "org.atria.Test.Calls";
const PATH: &str = "/org/atria/Test/Calls";
const INTERFACE: &str = "org.atria.Test.Calls";

struct Calls;

#[interface(name = "org.atria.Test.Calls")]
impl Calls {
    fn double(&self, number: u32) -> u32 {
        number * 2
    }

    async fn hang(&self) {
        std::future::pending::<()>().await;
    }
}

fn path() -> ObjectPath<'static> {
    ObjectPath::from_static_str_unchecked(PATH)
}

#[tokio::test]
async fn a_call_is_answered() {
    let bus = PrivateBus::start();
    let served = serve(&bus.address, NAME).await;
    served.object_server().at(PATH, Calls).await.unwrap();
    let client = Bus::connect(&bus.address).await.unwrap();
    let doubled: u32 = timeout(
        PATIENCE,
        call_no_autostart(
            client.connection(),
            NAME,
            &path(),
            INTERFACE,
            "Double",
            &(21_u32,),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(doubled, 42);
    assert!(unique(&served).starts_with(':'));
}

#[tokio::test]
async fn a_call_to_a_peer_that_never_answers_runs_out_as_a_timeout() {
    let bus = PrivateBus::start();
    let served = serve(&bus.address, NAME).await;
    served.object_server().at(PATH, Calls).await.unwrap();
    let client = Bus::connect(&bus.address).await.unwrap();
    // after the connect, whose own bound would run out while the daemon answers
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let error =
        call_no_autostart::<_, ()>(client.connection(), NAME, &path(), INTERFACE, "Hang", &())
            .await
            .unwrap_err();
    assert!(timed_out(&error), "{error}");
    assert!(started.elapsed() >= Duration::from_secs(5));
}

#[tokio::test]
async fn a_call_to_a_name_nobody_owns_fails_without_starting_it() {
    let bus = PrivateBus::start();
    let client = Bus::connect(&bus.address).await.unwrap();
    let error = call_no_autostart::<_, ()>(
        client.connection(),
        "org.atria.Test.Nobody",
        &path(),
        INTERFACE,
        "Double",
        &(1_u32,),
    )
    .await
    .unwrap_err();
    assert!(!timed_out(&error), "{error}");
}
