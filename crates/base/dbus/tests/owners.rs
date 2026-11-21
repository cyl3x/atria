//! Following bus names against a private `dbus-daemon`: an exact name and a namespace through
//! start, restart and leave, and `wait_any` for a name that exists already and one that appears
//! later. Nothing reaches the real buses.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::time::Duration;

use atria_dbus::{Bus, Name, Owners, wait_any};
use tokio::time::{sleep, timeout};
use zbus::names::OwnedBusName;

mod common;
use atria_test_support::PrivateBus;
use common::{PATIENCE, serve, unique};

/// Waits until `done` holds of `owners`, applying changes as they come.
async fn until(owners: &mut Owners, done: impl Fn(&Owners) -> bool) {
    timeout(PATIENCE, async {
        while !done(owners) {
            std::future::poll_fn(|cx| owners.poll_changed(cx))
                .await
                .unwrap();
        }
    })
    .await
    .expect("the owners reached the state");
}

fn owner_of(owners: &Owners, name: &str) -> Option<String> {
    owners.owner(name).map(ToString::to_string)
}

#[tokio::test]
async fn an_exact_name_is_followed_through_start_restart_and_leave() {
    const NAME: &str = "org.atria.Test.Daemon";
    let bus = PrivateBus::start();
    let follower = Bus::connect(&bus.address).await.unwrap();
    let mut owners = Owners::follow(&follower, &[Name::Exact(NAME)])
        .await
        .unwrap();
    assert_eq!(owners.owner(NAME), None);

    let first = serve(&bus.address, NAME).await;
    let changed = timeout(PATIENCE, std::future::poll_fn(|cx| owners.poll_changed(cx)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.into_iter().collect::<Vec<_>>(), [NAME]);
    assert_eq!(owner_of(&owners, NAME), Some(unique(&first)));

    drop(first);
    let second = serve(&bus.address, NAME).await;
    let wanted = Some(unique(&second));
    until(&mut owners, |owners| owner_of(owners, NAME) == wanted).await;

    drop(second);
    until(&mut owners, |owners| owners.owner(NAME).is_none()).await;
    assert_eq!(owners.owners().count(), 0);
}

#[tokio::test]
async fn a_namespace_is_followed_name_by_name() {
    const BELOW_A: &str = "org.atria.Test.Ns.A";
    const BELOW_B: &str = "org.atria.Test.Ns.B";
    const LOOKALIKE: &str = "org.atria.Test.Nsx";
    let bus = PrivateBus::start();
    let _lookalike = serve(&bus.address, LOOKALIKE).await;
    let a = serve(&bus.address, BELOW_A).await;
    let follower = Bus::connect(&bus.address).await.unwrap();
    let mut owners = Owners::follow(&follower, &[Name::Namespace("org.atria.Test.Ns")])
        .await
        .unwrap();
    // read at the start
    assert_eq!(owner_of(&owners, BELOW_A), Some(unique(&a)));
    assert_eq!(owner_of(&owners, LOOKALIKE), None);

    let b = serve(&bus.address, BELOW_B).await;
    until(&mut owners, |owners| owners.owner(BELOW_B).is_some()).await;
    let listed: Vec<_> = owners.owners().map(|(name, _owner)| name).collect();
    assert_eq!(listed, [BELOW_A, BELOW_B]);

    drop(a);
    until(&mut owners, |owners| owners.owner(BELOW_A).is_none()).await;
    assert_eq!(owner_of(&owners, BELOW_B), Some(unique(&b)));
}

#[tokio::test]
async fn wait_any_returns_at_once_for_a_name_that_exists() {
    const NAME: &str = "org.atria.Test.Present";
    let bus = PrivateBus::start();
    let _server = serve(&bus.address, NAME).await;
    timeout(
        PATIENCE,
        wait_any(
            &bus.address,
            &[Name::Exact("org.atria.Test.Absent"), Name::Exact(NAME)],
        ),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn wait_any_waits_for_a_name_to_appear() {
    const NAME: &str = "org.atria.Test.Later";
    let bus = PrivateBus::start();
    let address = bus.address.clone();
    let waiting = tokio::spawn(async move { wait_any(&address, &[Name::Namespace(NAME)]).await });
    sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());

    let _server = serve(&bus.address, "org.atria.Test.Later.Daemon").await;
    timeout(PATIENCE, waiting).await.unwrap().unwrap().unwrap();
}

fn bus_name(name: &str) -> OwnedBusName {
    OwnedBusName::try_from(name).unwrap()
}

#[tokio::test]
async fn a_name_that_arrives_at_runtime_is_followed_until_it_is_dropped() {
    const WELL_KNOWN: &str = "org.atria.Test.Runtime";
    let bus = PrivateBus::start();
    let follower = Bus::connect(&bus.address).await.unwrap();
    let mut owners = Owners::follow(&follower, &[]).await.unwrap();

    // a unique name is its own owner while its connection lasts
    let client = serve(&bus.address, "org.atria.Test.Client").await;
    let unique_name = unique(&client);
    owners.follow_name(bus_name(&unique_name)).await.unwrap();
    owners.follow_name(bus_name(&unique_name)).await.unwrap();
    assert_eq!(owner_of(&owners, &unique_name), Some(unique_name.clone()));
    drop(client);
    until(&mut owners, |owners| owners.owner(&unique_name).is_none()).await;

    // a well-known name nobody owns yet: its owner appearing is a change
    owners.follow_name(bus_name(WELL_KNOWN)).await.unwrap();
    assert_eq!(owner_of(&owners, WELL_KNOWN), None);
    let first = serve(&bus.address, WELL_KNOWN).await;
    let changed = timeout(PATIENCE, std::future::poll_fn(|cx| owners.poll_changed(cx)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.into_iter().collect::<Vec<_>>(), [WELL_KNOWN]);
    assert_eq!(owner_of(&owners, WELL_KNOWN), Some(unique(&first)));

    // dropped: nothing tracks its owner, and what happens to it is no change
    owners.unfollow_name(&bus_name(WELL_KNOWN));
    assert_eq!(owner_of(&owners, WELL_KNOWN), None);
    drop(first);
    let _other = serve(&bus.address, "org.atria.Test.Other").await;
    assert!(
        timeout(
            Duration::from_millis(400),
            std::future::poll_fn(|cx| owners.poll_changed(cx))
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn unfollowing_leaves_a_name_the_code_follows_alone() {
    const NAME: &str = "org.atria.Test.Both";
    let bus = PrivateBus::start();
    let daemon = serve(&bus.address, NAME).await;
    let follower = Bus::connect(&bus.address).await.unwrap();
    let mut owners = Owners::follow(&follower, &[Name::Exact(NAME)])
        .await
        .unwrap();
    owners.follow_name(bus_name(NAME)).await.unwrap();
    owners.unfollow_name(&bus_name(NAME));
    assert_eq!(owner_of(&owners, NAME), Some(unique(&daemon)));
    drop(daemon);
    until(&mut owners, |owners| owners.owner(NAME).is_none()).await;
}

#[tokio::test]
async fn a_change_wakes_the_polled_owners_with_no_other_event() {
    #[derive(Default)]
    struct Wakes(tokio::sync::Notify);
    impl std::task::Wake for Wakes {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.notify_one();
        }
    }

    const NAME: &str = "org.atria.Test.Woken";
    let bus = PrivateBus::start();
    let follower = Bus::connect(&bus.address).await.unwrap();
    let mut owners = Owners::follow(&follower, &[Name::Exact(NAME)])
        .await
        .unwrap();
    let wake_log = std::sync::Arc::new(Wakes::default());
    let waker = std::task::Waker::from(std::sync::Arc::clone(&wake_log));
    let mut context = std::task::Context::from_waker(&waker);
    assert!(owners.poll_changed(&mut context).is_pending());

    let daemon = serve(&bus.address, NAME).await;
    timeout(PATIENCE, wake_log.0.notified())
        .await
        .expect("the name change woke the poll");
    let std::task::Poll::Ready(Ok(changed)) = owners.poll_changed(&mut context) else {
        panic!("the woken poll had a change");
    };
    assert_eq!(changed.into_iter().collect::<Vec<_>>(), [NAME]);
    drop(daemon);
}
