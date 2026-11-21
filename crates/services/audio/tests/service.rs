//! The audio service on the actor runtime, without a PipeWire: a socket that's missing, one that
//! appears and takes the connection without ever answering, and one that goes away again. The
//! service with a real PipeWire is `tests/headless.rs`.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]
use std::os::unix::net::UnixListener;
use std::time::Duration;

use atria_audio::{Audio, AudioConfig};
use atria_core::Availability;
use atria_core::spawn_blocking;
use atria_test_support::Running;
use tempfile::TempDir;
use tokio::task::LocalSet;
use tokio::time::timeout;

/// Virtual time: a wait that should end fails fast instead of hanging.
const A_DAY: Duration = Duration::from_hours(24);

/// Runs the test body on a `LocalSet`, as the services thread runs actors.
macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

/// Waits for an availability matching `wanted`. No timeout: the PipeWire thread runs outside
/// tokio's paused clock, which would otherwise race it.
async fn reach(
    running: &mut Running<Audio>,
    wanted: impl Fn(&Availability) -> bool,
) -> Availability {
    loop {
        let current = running.availability.borrow_and_update().clone();
        if wanted(&current) {
            return current;
        }
        running.availability.changed().await.unwrap();
    }
}

fn unavailable_because(reason: &str) -> impl Fn(&Availability) -> bool {
    move |availability| matches!(availability, Availability::Unavailable { detail, .. } if detail.starts_with(reason))
}

#[tokio::test(start_paused = true)]
async fn the_socket_is_watched_while_missing_and_a_closed_connection_is_unavailable() {
    local!(async {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pipewire-0");
        let mut running = Running::<Audio>::start(AudioConfig::new(path.clone()));

        let reason = format!("connecting to PipeWire at {}", path.display());
        reach(&mut running, unavailable_because(&reason)).await;
        assert!(
            timeout(A_DAY, running.availability.changed())
                .await
                .is_err(),
            "restarted without a socket"
        );

        // takes the connection and never answers
        let listener = UnixListener::bind(&path).unwrap();
        let (connection, _) = spawn_blocking(move || listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            *running.availability.borrow_and_update(),
            Availability::Starting
        );

        // closing it ends the connection, as a PipeWire that exits does
        drop(connection);
        reach(
            &mut running,
            unavailable_because("PipeWire closed the connection"),
        )
        .await;
        // the socket file left behind refuses connections, so it isn't taken for PipeWire's return
        assert!(
            timeout(A_DAY, running.availability.changed())
                .await
                .is_err(),
            "restarted on a socket left behind"
        );
        running.shutdown().await;
    });
}
