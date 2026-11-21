//! Which outputs the compositor has powered off, from `wlr-output-power-management-unstable-v1`.
//!
//! Only the mode is read, never set. The compositor allows one `zwlr_output_power_v1` per output
//! and client pair: a second object for an output (from any client) gets `failed`, so while this
//! client holds one, a tool such as `wlopm` can't take that output's power, and an output another
//! client already holds stays unknown here (counted as on).

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, QueueHandle, WEnum, protocol::wl_output::WlOutput};
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1::{
    self, Mode, ZwlrOutputPowerV1,
};

use crate::state::State;

/// What the compositor last said about one output's power.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Power {
    /// Nothing yet, or the compositor refused the object (`failed`).
    Unknown,
    On,
    Off,
}

/// An output's power object and what it reported.
pub(crate) struct Entry {
    pub(crate) output: WlOutput,
    /// `None` once the compositor sent `failed`: the object is destroyed and not asked for again.
    pub(crate) object: Option<ZwlrOutputPowerV1>,
    pub(crate) power: Power,
}

/// The names of the powered-off outputs, sorted so equal sets compare equal.
pub(crate) fn powered_off<'a>(
    outputs: impl IntoIterator<Item = (Option<&'a str>, Power)>,
) -> Vec<String> {
    let mut names: Vec<String> = outputs
        .into_iter()
        .filter(|(_, power)| *power == Power::Off)
        .filter_map(|(name, _)| name.map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// User data of an output's `zwlr_output_power_v1`: the output it belongs to.
pub(crate) struct PowerData(pub(crate) WlOutput);

impl Dispatch2<ZwlrOutputPowerV1, State> for PowerData {
    fn event(
        &self,
        state: &mut State,
        _: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            zwlr_output_power_v1::Event::Mode { mode } => {
                let power = match mode {
                    WEnum::Value(Mode::Off) => Power::Off,
                    WEnum::Value(Mode::On) => Power::On,
                    _ => Power::Unknown,
                };
                state.set_output_power(&self.0, power, false);
            }
            zwlr_output_power_v1::Event::Failed => {
                state.set_output_power(&self.0, Power::Unknown, true);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_outputs_reported_off_count() {
        let names = powered_off([
            (Some("HDMI-A-1"), Power::Off),
            (Some("DP-1"), Power::On),
            (Some("eDP-1"), Power::Unknown),
            (None, Power::Off),
            (Some("DP-2"), Power::Off),
        ]);
        assert_eq!(names, ["DP-2", "HDMI-A-1"]);
    }
}
