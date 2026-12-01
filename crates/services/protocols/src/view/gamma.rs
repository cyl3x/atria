//! The `Gamma` global: the outputs' colour temperature and brightness.

use atria_core::UnavailableReason;
use atria_core::definition::{Action, Activity, Project, Shape, View};

use crate::ProtocolsState;
use crate::gamma::{NEUTRAL_TEMPERATURE, Tint};
use crate::state::OutputId;

/// One output and the tint it has.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "GammaOutput")]
pub struct GammaOutputRow {
    /// The output's name, such as `DP-1`; the same as `OutputHead.id`.
    pub id: String,
    /// Whether the shell holds the output's gamma with a tint on it. False for an output without
    /// a tint, and for one that another client took.
    pub active: bool,
    /// The colour temperature in kelvin; 6500 while the output isn't `active`.
    pub temperature: u32,
    /// The brightness factor, 0.1 to 1; 1 while the output isn't `active`.
    pub brightness: f32,
}

/// The colour temperature and brightness of the outputs (night light), on any compositor with
/// `wlr-gamma-control`, from the protocols service.
///
/// The compositor keeps a gamma table for as long as the client that set it holds it: a table is
/// reset when the shell exits, restarts or crashes, and when another client (gammastep, wlsunset)
/// takes the output. `set` and `reset` are for the run of the shell; a `GammaLease` holds a tint
/// for as long as the element exists. While no tint is set, nothing is held, and the outputs are
/// as the compositor shows them.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Gamma",
    availability,
    available_doc = "Whether the service reaches the compositor and the compositor has `wlr-gamma-control`; `availability` is `not-supported` when it hasn't. The list is empty while it isn't."
)]
pub struct GammaView {
    /// Every output, by name, with its tint. The `id`s stay put.
    #[view(key = id, watched)]
    pub outputs: Vec<GammaOutputRow>,
    /// Whether a `GammaLease` holds the tint of every output that has none of its own.
    pub leased: bool,
}

impl Project<ProtocolsState> for GammaView {
    fn project(state: &ProtocolsState, (): &()) -> Self {
        let gamma = &state.gamma;
        Self {
            outputs: gamma
                .outputs
                .iter()
                .map(|output| GammaOutputRow {
                    id: output.id.0.clone(),
                    active: output.active,
                    temperature: output.tint.temperature,
                    brightness: output.tint.brightness,
                })
                .collect(),
            leased: gamma.leased,
        }
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        super::needs_protocol(state.gamma.supported)
    }
}

/// Tints every output without a tint of its own while it exists.
///
/// It holds also while every bar is hidden: a dimmed screen must not light up behind a fullscreen
/// window. When it goes, the tint all outputs had comes back: the one `set-all` gave, or none.
/// Elements that disagree give the warmest and dimmest of their values.
#[derive(Debug, Clone, PartialEq, Activity)]
#[activity(logic)]
pub struct GammaLease {
    /// The colour temperature in kelvin, 1000 to 10000 (6500 is neutral, lower is warmer);
    /// values outside are brought in.
    #[join(min)]
    pub temperature: i32,
    /// The brightness factor, 0.1 to 1; values outside are brought in.
    #[join(min)]
    pub brightness: f32,
}

impl Default for GammaLease {
    fn default() -> Self {
        Self {
            temperature: i32::try_from(NEUTRAL_TEMPERATURE).unwrap_or(6500),
            brightness: 1.0,
        }
    }
}

impl GammaLease {
    /// The tint the element asks for.
    pub(crate) fn tint(&self) -> Tint {
        tint(self.temperature, self.brightness)
    }
}

/// Tints the output `output-id` until `reset` or the end of the shell's run.
///
/// It beats `set-all` and a `GammaLease` for that output. The temperature is in kelvin, 1000 to
/// 10000 (6500 is neutral, lower is warmer), the brightness 0.1 to 1; values outside are brought
/// in.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = output_id)]
pub struct Set {
    /// The output's `id`.
    pub output_id: OutputId,
    /// The colour temperature in kelvin.
    pub temperature: i32,
    /// The brightness factor.
    pub brightness: f32,
}

/// Tints every output, the ones that appear later too, except those with a tint of their own,
/// until `reset-all` or the end of the shell's run. A `GammaLease` shows over it while it exists.
/// `temperature` and `brightness` are as for `set`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = none)]
pub struct SetAll {
    /// The colour temperature in kelvin.
    pub temperature: i32,
    /// The brightness factor.
    pub brightness: f32,
}

/// Takes the tint off the output `output-id`, whatever `set-all` says; a later `set` tints it
/// again.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Reset {
    /// The output's `id`.
    pub output_id: OutputId,
}

/// Takes every tint off.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct ResetAll;

/// A tint from a config's numbers, brought into range.
pub(crate) fn tint(temperature: i32, brightness: f32) -> Tint {
    Tint::new(u32::try_from(temperature).unwrap_or(0), brightness)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lease_asks_for_the_tint_its_numbers_say_brought_into_range() {
        let lease = GammaLease {
            temperature: 3500,
            brightness: 0.4,
        };
        assert_eq!(lease.tint(), Tint::new(3500, 0.4));
        let wild = GammaLease {
            temperature: -5,
            brightness: 7.0,
        };
        assert_eq!(wild.tint(), Tint::new(1000, 1.0));
    }

    #[test]
    fn an_element_without_numbers_asks_for_no_change() {
        assert!(GammaLease::default().tint().is_neutral());
    }
}
