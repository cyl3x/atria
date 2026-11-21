//! The gamma service against a fake compositor that speaks `zwlr_gamma_control_v1` and nothing
//! else: what the service puts on the wire (the tables, when a control is destroyed), and how it
//! takes the compositor's answers (a control taken by another client, an output that can't be
//! tinted). The real sway of the headless session has no gamma support on its outputs
//! (`tests/gamma.rs`), so this is where tinting is checked end to end, with no display needed.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

#[path = "fake/mod.rs"]
mod fake;

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::time::Duration;

use atria_protocols::{GammaState, OutputId, Tint};
use fake::{Base, Command, GammaTarget, OutputName, Started as Running, until};
use tempfile::TempDir;
use tokio::task::LocalSet;
use wayland_protocols_wlr::gamma_control::v1::server::{
    zwlr_gamma_control_manager_v1::{self, ZwlrGammaControlManagerV1},
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New};

const OUTPUT: &str = "FAKE-1";
const SIZE: u32 = 256;

/// What the fake compositor saw a client do to the gamma of an output.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    /// A table: the last entry of each ramp, red, green and blue, and the number of entries.
    Table { last: [u16; 3], entries: usize },
    /// The control ended, by a request or by the client leaving: the output is back to normal.
    Reset,
}

#[derive(Debug)]
struct Gamma {
    seen: Vec<Seen>,
    /// The size of the ramps; 0 makes every control fail at once, as an output without gamma does.
    size: u32,
    control: Option<ZwlrGammaControlV1>,
}

type State = Base<Gamma>;

impl GlobalDispatch<ZwlrGammaControlManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrGammaControlManagerV1,
        request: zwlr_gamma_control_manager_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_gamma_control_manager_v1::Request::GetGammaControl { id, .. } = request {
            let control = init.init(id, ());
            let size = state.inner.size;
            if size == 0 {
                control.failed();
                return;
            }
            if let Some(held) = state.inner.control.replace(control.clone()) {
                held.failed();
            }
            control.gamma_size(size);
        }
    }
}

impl Dispatch<ZwlrGammaControlV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _control: &ZwlrGammaControlV1,
        request: zwlr_gamma_control_v1::Request,
        (): &(),
        _handle: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_gamma_control_v1::Request::SetGamma { fd } = request {
            let file = File::from(fd);
            let mut bytes = vec![0_u8; usize::try_from(SIZE).unwrap() * 3 * 2];
            file.read_exact_at(&mut bytes, 0)
                .expect("a table of 3 ramps");
            let values: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_ne_bytes(*pair))
                .collect();
            let ramp = usize::try_from(SIZE).unwrap();
            state.inner.seen.push(Seen::Table {
                last: [values[ramp - 1], values[2 * ramp - 1], values[3 * ramp - 1]],
                entries: values.len() / 3,
            });
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, control: &ZwlrGammaControlV1, (): &()) {
        // a control that failed was dropped from the list already: its end isn't a reset
        if state.inner.control.as_ref() == Some(control) {
            state.inner.control = None;
            state.inner.seen.push(Seen::Reset);
        }
    }
}

/// The compositor, with what it saw.
struct Fake {
    core: fake::Fake<Gamma>,
}

impl Fake {
    fn start(dir: &Path, size: u32) -> Self {
        let inner = Gamma {
            seen: Vec::new(),
            size,
            control: None,
        };
        let core = fake::Fake::start(dir, "fake-gamma-0", inner, |_, handle| {
            handle.create_global::<State, WlOutput, _>(4, OutputName(OUTPUT.into()));
            handle.create_global::<State, ZwlrGammaControlManagerV1, ()>(1, ());
        });
        Self { core }
    }

    fn seen(&self) -> Vec<Seen> {
        self.core.call(|state, _| state.inner.seen.clone())
    }

    async fn seen_until(&self, check: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        self.core
            .until(|state| state.inner.seen.clone(), |seen| check(seen))
            .await
    }

    /// Nothing more arrives for a moment.
    async fn assert_quiet(&self) {
        let before = self.seen();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(self.seen(), before);
    }

    /// Another client takes the control of the output: the holder's control fails.
    fn take(&self) {
        self.core.call(|state, _| {
            if let Some(held) = state.inner.control.take() {
                held.failed();
            }
        });
    }
}

async fn start(fake: &Fake) -> Running {
    fake::start(&fake.core.socket).await
}

fn warm() -> Tint {
    Tint::new(3500, 0.8)
}

fn all(tint: Tint) -> Command {
    Command::SetGamma {
        target: GammaTarget::All,
        tint,
    }
}

fn is_table(seen: &Seen) -> bool {
    matches!(seen, Seen::Table { .. })
}

fn active(state: &GammaState) -> bool {
    state.outputs.iter().any(|output| output.active)
}

#[tokio::test]
async fn an_advertised_protocol_is_supported_with_nothing_wanted_and_no_control_is_taken() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), SIZE);
            let mut running = start(&fake).await;

            let state = until(&mut running.states.gamma, |state| state.supported.is_some()).await;
            assert_eq!(state.supported, Some(true));
            assert_eq!(state.outputs, []);
            fake.assert_quiet().await;
            assert_eq!(fake.seen(), []);

            // a protocol the compositor lacks is answered too
            let state = running.states.workspaces.get();
            assert_eq!(state.supported, Some(false));
            assert_eq!(state.workspaces, []);
        })
        .await;
}

#[tokio::test]
async fn a_tint_is_a_table_of_three_ramps_and_a_reset_releases_the_control() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), SIZE);
            let mut running = start(&fake).await;

            // listed, and nothing held yet
            running.commands.send(Command::WantGamma(true));
            let state = until(&mut running.states.gamma, |state| !state.outputs.is_empty()).await;
            assert_eq!(state.supported, Some(true));
            assert_eq!(state.outputs[0].id, OutputId(OUTPUT.into()));
            assert!(!state.outputs[0].active);
            fake.assert_quiet().await;
            assert_eq!(fake.seen(), []);

            running.commands.send(all(warm()));
            let state = until(&mut running.states.gamma, active).await;
            assert_eq!(state.outputs[0].tint, warm());
            let seen = fake.seen_until(|seen| seen.iter().any(is_table)).await;
            let [Seen::Table { last, entries }] = seen[..] else {
                panic!("one table: {seen:?}");
            };
            assert_eq!(entries, 256);
            // dimmed to 0.8 of full, warmer: blue below green below red
            assert_eq!(last[0], 52_428);
            assert!(last[2] < last[1] && last[1] < last[0], "{last:?}");

            // another tint replaces the table; the same one again sends nothing
            running.commands.send(all(Tint::new(6500, 0.5)));
            fake.seen_until(|seen| seen.iter().filter(|seen| is_table(seen)).count() == 2)
                .await;
            running.commands.send(all(Tint::new(6500, 0.5)));
            fake.assert_quiet().await;

            // a reset ends the control, which is what puts the output back to normal
            running.commands.send(Command::ResetGamma(GammaTarget::All));
            let state = until(&mut running.states.gamma, |state| !active(state)).await;
            assert!(!state.leased);
            let seen = fake.seen_until(|seen| seen.contains(&Seen::Reset)).await;
            assert_eq!(seen.last(), Some(&Seen::Reset));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn nothing_is_held_while_no_tint_is_wanted_and_a_neutral_tint_is_none() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), SIZE);
            let mut running = start(&fake).await;
            running.commands.send(Command::WantGamma(true));
            until(&mut running.states.gamma, |state| !state.outputs.is_empty()).await;

            running.commands.send(all(Tint::NEUTRAL));
            fake.assert_quiet().await;
            assert_eq!(fake.seen(), []);
            assert!(!active(&running.states.gamma.get()));

            // one output's own tint, and then off again, with the others as they were
            running.commands.send(Command::SetGamma {
                target: GammaTarget::Output(OutputId(OUTPUT.into())),
                tint: warm(),
            });
            until(&mut running.states.gamma, active).await;
            running
                .commands
                .send(Command::ResetGamma(GammaTarget::Output(OutputId(
                    OUTPUT.into(),
                ))));
            until(&mut running.states.gamma, |state| !active(state)).await;
            fake.seen_until(|seen| seen.contains(&Seen::Reset)).await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_lease_holds_the_tint_while_it_is_placed_and_releases_the_control_when_it_goes() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), SIZE);
            let mut running = start(&fake).await;

            running.commands.send(Command::LeaseGamma(Some(warm())));
            let state = until(&mut running.states.gamma, |state| {
                state.leased && active(state)
            })
            .await;
            assert_eq!(state.outputs[0].tint, warm());

            running.commands.send(Command::LeaseGamma(None));
            until(&mut running.states.gamma, |state| {
                !state.leased && !active(state)
            })
            .await;
            fake.seen_until(|seen| seen.contains(&Seen::Reset)).await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_lease_gives_back_the_tint_all_outputs_had() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), SIZE);
            let mut running = start(&fake).await;
            running.commands.send(all(Tint::new(4500, 1.0)));
            until(&mut running.states.gamma, active).await;

            running.commands.send(Command::LeaseGamma(Some(warm())));
            let state = until(&mut running.states.gamma, |state| {
                state.leased && state.outputs.iter().any(|output| output.tint == warm())
            })
            .await;
            assert!(state.leased);

            running.commands.send(Command::LeaseGamma(None));
            until(&mut running.states.gamma, |state| {
                !state.leased
                    && state
                        .outputs
                        .iter()
                        .any(|output| output.tint == Tint::new(4500, 1.0))
            })
            .await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn another_client_taking_the_output_is_not_fought() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), SIZE);
            let mut running = start(&fake).await;
            running.commands.send(Command::LeaseGamma(Some(warm())));
            until(&mut running.states.gamma, |state| {
                state.leased && active(state)
            })
            .await;
            let before = fake.seen_until(|seen| seen.iter().any(is_table)).await;

            fake.take();
            until(&mut running.states.gamma, |state| !active(state)).await;
            // no table, no reset and no new control: the output is the other client's now
            fake.assert_quiet().await;
            assert_eq!(fake.seen(), before);
            running.commands.send(Command::LeaseGamma(None));
            fake.assert_quiet().await;
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn an_output_that_cannot_be_tinted_is_not_asked_again() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), 0);
            let mut running = start(&fake).await;
            running.commands.send(Command::WantGamma(true));
            running.commands.send(all(warm()));
            let state = until(&mut running.states.gamma, |state| !state.outputs.is_empty()).await;
            assert_eq!(state.supported, Some(true));
            fake.assert_quiet().await;
            assert!(!active(&running.states.gamma.get()));
            let asked = fake.seen();

            // a lease over an output that can't take it doesn't ask either: it is shown, held by no one
            running
                .commands
                .send(Command::LeaseGamma(Some(Tint::new(4000, 1.0))));
            until(&mut running.states.gamma, |state| state.leased).await;
            fake.assert_quiet().await;
            assert_eq!(fake.seen(), asked);
            assert!(!active(&running.states.gamma.get()));
            running.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn an_output_that_appears_later_gets_the_tint_for_all() {
    LocalSet::new()
        .run_until(async {
            let dir = TempDir::new().unwrap();
            let fake = Fake::start(dir.path(), SIZE);
            let mut running = start(&fake).await;
            // the tint is wanted before the outputs are known
            running.commands.send(all(warm()));
            until(&mut running.states.gamma, active).await;
            fake.seen_until(|seen| seen.iter().any(is_table)).await;
            running.shutdown().await;
            fake.seen_until(|seen| seen.contains(&Seen::Reset)).await;
        })
        .await;
}
