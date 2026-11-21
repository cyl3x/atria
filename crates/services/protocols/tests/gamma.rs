//! The gamma service against the real sway of a headless session (docs/testing.md, "Headless
//! session"). Ignored by default; run it inside a session:
//!
//! ```text
//! headless -n NAME run cargo test -p atria-protocols --test gamma -- --ignored --nocapture
//! ```
//!
//! Sway advertises `zwlr_gamma_control_manager_v1`, but the headless backend's outputs have no
//! gamma table (with the pixman and the gles2 renderer alike): every control fails at once. So this
//! checks the degradation, which is what a nested compositor or a virtual output does too: the
//! outputs are listed, a tint isn't applied, a lease ends, and nothing is asked again. Tinting
//! itself is checked against a fake compositor (`tests/gamma_fake.rs`).

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

#[path = "fake/mod.rs"]
mod fake;

use std::time::Duration;

use atria_e2e::Session;
use atria_protocols::Tint;
use fake::{Command, GammaTarget, Started, until};
use tokio::task::LocalSet;

#[tokio::test(flavor = "current_thread")]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
async fn real_sway_without_gamma_tables_degrades_to_untinted_outputs() {
    LocalSet::new().run_until(degrades()).await;
}

async fn degrades() {
    let session = Session::require();
    let mut running: Started = fake::start(&session.display_socket()).await;

    // nothing wanted: the registry already says the protocol is there, and no control is taken
    until(&mut running.states.gamma, |state| state.supported.is_some()).await;
    assert_eq!(running.states.gamma.get().supported, Some(true));
    assert_eq!(running.states.gamma.get().outputs, []);
    running.commands.send(Command::WantGamma(true));
    let state = until(&mut running.states.gamma, |state| !state.outputs.is_empty()).await;
    assert_eq!(state.supported, Some(true));
    assert!(state.outputs.iter().all(|output| !output.active));

    // a tint the output can't take, and a lease over it: it is held while it is placed, by no one
    running.commands.send(Command::SetGamma {
        target: GammaTarget::All,
        tint: Tint::new(3500, 0.8),
    });
    running
        .commands
        .send(Command::LeaseGamma(Some(Tint::new(3000, 1.0))));
    until(&mut running.states.gamma, |state| state.leased).await;
    // nothing is asked again: there is no event to wait for, so the state gets a moment to change
    tokio::time::sleep(Duration::from_millis(500)).await;
    let state = running.states.gamma.get();
    assert_eq!(state.supported, Some(true));
    assert!(
        state.outputs.iter().all(|output| !output.active),
        "{state:?}"
    );
    running.commands.send(Command::LeaseGamma(None));
    until(&mut running.states.gamma, |state| !state.leased).await;

    running.shutdown().await;
}
