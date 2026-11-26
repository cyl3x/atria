//! Gamma control: the objects bound while a tint is wanted, one `zwlr_gamma_control_v1` per output
//! that has one.
//!
//! A gamma table belongs to the client that set it: the compositor resets an output's table when
//! the control is destroyed, when the connection closes, and when the process dies. So releasing a
//! control is how an output goes back to normal, a restarted shell starts from untinted outputs,
//! and the compositor lets one client hold an output's control at a time: another client that
//! asks for it makes ours `failed`, which this module takes as "someone else changed it" and
//! doesn't fight. An output that can't be tinted at all (a headless or nested compositor, a
//! virtual output) answers `failed` at once, without a size, and is handled the same way: the
//! tint is not asked of it again until another is wanted.
//!
//! # Notes
//!
//! - **Gamma.** `src/gamma.rs` is the pure part (a `Tint` of kelvin and brightness, Tanner
//!   Helland's black-body approximation normalised so 6500 K is exactly neutral, the three-ramp
//!   `u16` table, the demand: a tint for all outputs and overrides for single ones);
//!   `src/client/gamma.rs` is the Wayland part, one `zwlr_gamma_control_v1` per output **that has a
//!   tint**. **A gamma table belongs to the client that set it:** the compositor resets an output's
//!   table when the control is destroyed, the connection closes or the process dies. So releasing
//!   the control is how an output goes back to normal, nothing needs restoring after a crash, and a
//!   restarted shell begins untinted. A neutral tint wants no control, and with no tint set nothing is held (reading
//!   `Gamma.outputs` only lists the outputs). The table goes through a `memfd`
//!   written at offset 0 (the compositor reads from the start) after the compositor's `gamma_size`;
//!   another table replaces it on the same control. `failed` is how the compositor says another
//!   client took the output, and also how an output without gamma answers at once (no size): either
//!   way the service doesn't ask again for that tint; an
//!   output that goes away drops its control. **The headless sway's outputs have no gamma table**
//!   (every control fails at once, pixman and gles2 alike), so a real tint can't be seen there.

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::AsFd as _;
use std::os::unix::fs::FileExt as _;

use tracing::{debug, warn};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};

use super::{Client, Demand};
use crate::gamma::{GammaDemand, Tint};
use crate::state::{GammaOutput, GammaState, OutputId};

/// What is bound for gamma, and what is asked of it.
#[derive(Debug, Default)]
pub(super) struct LiveGamma {
    manager: Option<ZwlrGammaControlManagerV1>,
    /// The control of each output that has one, by the output's global name.
    controls: HashMap<u32, Control>,
    /// Outputs whose control failed for the tint, by the output's global name: not asked again
    /// until the output is to have another tint.
    lost: HashMap<u32, Tint>,
    wanted: GammaDemand,
    leased: bool,
}

#[derive(Debug)]
struct Control {
    proxy: ZwlrGammaControlV1,
    /// The entries of each ramp; known once the compositor has said.
    size: Option<u32>,
    /// What the compositor has been given.
    applied: Option<Tint>,
}

impl Client {
    pub(super) fn watch_gamma(&mut self, demand: &Demand) {
        if !demand.wants_gamma() {
            self.stop_gamma();
            return;
        }
        let live = self.gamma.get_or_insert_with(|| LiveGamma {
            manager: self.globals.bind(&self.qh, 1..=1, ()).ok(),
            ..LiveGamma::default()
        });
        live.wanted.clone_from(&demand.gamma);
        live.leased = demand.gamma_leased;
        self.sync_gamma();
    }

    fn stop_gamma(&mut self) {
        let Some(live) = self.gamma.take() else {
            return;
        };
        for control in live.controls.into_values() {
            control.proxy.destroy();
        }
        if let Some(manager) = live.manager {
            manager.destroy();
        }
        self.updates.gamma = Some(GammaState::default());
    }

    /// Brings the controls in line with what is wanted for each output, then publishes.
    pub(super) fn sync_gamma(&mut self) {
        let Some(live) = &mut self.gamma else {
            return;
        };
        if let Some(manager) = &live.manager {
            for (name, output) in &self.outputs {
                let Some(output_name) = &output.name else {
                    continue;
                };
                let wanted = live.wanted.tint_for(&OutputId(output_name.clone()));
                if wanted != live.lost.get(name).copied() {
                    live.lost.remove(name);
                }
                match wanted {
                    None => {
                        if let Some(control) = live.controls.remove(name) {
                            control.proxy.destroy();
                        }
                    }
                    Some(tint) if !live.lost.contains_key(name) => {
                        let control = live.controls.entry(*name).or_insert_with(|| Control {
                            proxy: manager.get_gamma_control(&output.proxy, &self.qh, *name),
                            size: None,
                            applied: None,
                        });
                        if let Some(size) = control.size
                            && control.applied != Some(tint)
                        {
                            match set_table(&control.proxy, size, tint) {
                                Ok(()) => control.applied = Some(tint),
                                Err(error) => {
                                    warn!(
                                        output = output_name,
                                        error = &error as &dyn std::error::Error,
                                        "the gamma table couldn't be made"
                                    );
                                }
                            }
                        }
                    }
                    Some(_lost) => {}
                }
            }
        }
        self.refresh_gamma();
    }

    /// Lets go of an output's control, for an output that is gone.
    pub(super) fn drop_gamma_output(&mut self, name: u32) {
        if let Some(live) = &mut self.gamma {
            if let Some(control) = live.controls.remove(&name) {
                control.proxy.destroy();
            }
            live.lost.remove(&name);
        }
        self.refresh_gamma();
    }

    pub(super) fn refresh_gamma(&mut self) {
        let Some(live) = &self.gamma else {
            return;
        };
        let mut outputs: Vec<GammaOutput> = self
            .outputs
            .iter()
            .filter_map(|(name, output)| {
                let applied = live.controls.get(name).and_then(|control| control.applied);
                Some(GammaOutput {
                    id: OutputId(output.name.clone()?),
                    active: applied.is_some(),
                    tint: applied.unwrap_or(Tint::NEUTRAL),
                })
            })
            .collect();
        outputs.sort_by(|a, b| a.id.cmp(&b.id));
        self.updates.gamma = Some(GammaState {
            supported: Some(live.manager.is_some()),
            outputs,
            leased: live.leased,
        });
    }
}

/// Sends the table for `tint` in a file of its own, as the protocol wants it.
fn set_table(proxy: &ZwlrGammaControlV1, size: u32, tint: Tint) -> std::io::Result<()> {
    let bytes: Vec<u8> = tint
        .table(size)
        .into_iter()
        .flat_map(u16::to_ne_bytes)
        .collect();
    let file = File::from(
        rustix::fs::memfd_create("atria-gamma", rustix::fs::MemfdFlags::CLOEXEC)
            .map_err(std::io::Error::from)?,
    );
    // at offset 0 and without moving the file's position: the compositor reads from the start
    file.write_all_at(&bytes, 0)?;
    proxy.set_gamma(file.as_fd());
    debug!(size, temperature = tint.temperature, "set a gamma table");
    Ok(())
}

wayland_client::delegate_noop!(Client: ignore ZwlrGammaControlManagerV1);

impl Dispatch<ZwlrGammaControlV1, u32> for Client {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrGammaControlV1,
        event: zwlr_gamma_control_v1::Event,
        output: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.events.gamma.count();
        let Some(live) = &mut state.gamma else {
            return;
        };
        match event {
            zwlr_gamma_control_v1::Event::GammaSize { size } => {
                if let Some(control) = live.controls.get_mut(output) {
                    control.size = Some(size);
                }
                state.sync_gamma();
            }
            zwlr_gamma_control_v1::Event::Failed => {
                if let Some(control) = live.controls.remove(output) {
                    debug!(output, "the gamma control failed: another client has it");
                    let wanted = control.applied.or_else(|| {
                        state
                            .outputs
                            .get(output)
                            .and_then(|known| live.wanted.tint_for(&OutputId(known.name.clone()?)))
                    });
                    if let Some(tint) = wanted {
                        live.lost.insert(*output, tint);
                    }
                    control.proxy.destroy();
                }
                state.refresh_gamma();
            }
            _ => warn!("a gamma event this version doesn't know"),
        }
    }
}
