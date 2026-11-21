//! Colour temperature and brightness as gamma tables: the tint a config asks for, which outputs
//! get which, and the ramps `zwlr_gamma_control_v1` takes. Pure; the connection is `client/gamma.rs`.

use std::collections::BTreeMap;

use crate::state::OutputId;

/// The colour temperature that leaves colours as they are, in kelvin: the white point of sRGB.
pub const NEUTRAL_TEMPERATURE: u32 = 6500;
/// The coolest and warmest temperatures a [`Tint`] takes, in kelvin.
const TEMPERATURES: std::ops::RangeInclusive<u32> = 1000..=10_000;
/// The dimmest a [`Tint`] gets: a screen can't be set black from here.
const MIN_BRIGHTNESS: f32 = 0.1;

/// A colour temperature and a brightness, applied to an output through its gamma table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tint {
    /// The white point in kelvin, from 1000 (a candle) to 10000 (blue sky); 6500 leaves colours
    /// as they are, lower is warmer.
    pub temperature: u32,
    /// How bright, from 0.1 to 1: the gamma ramp is scaled by it. 1 leaves brightness as it is.
    pub brightness: f32,
}

impl Tint {
    /// The tint that changes nothing.
    pub const NEUTRAL: Self = Self {
        temperature: NEUTRAL_TEMPERATURE,
        brightness: 1.0,
    };

    /// A tint with its values brought into range: a temperature outside 1000 to 10000 K takes the
    /// nearest end, a brightness outside 0.1 to 1 likewise, and one that isn't a number is 1.
    pub fn new(temperature: u32, brightness: f32) -> Self {
        Self {
            temperature: temperature.clamp(*TEMPERATURES.start(), *TEMPERATURES.end()),
            brightness: if brightness.is_nan() {
                1.0
            } else {
                brightness.clamp(MIN_BRIGHTNESS, 1.0)
            },
        }
    }

    /// Whether it changes nothing, so no gamma control is needed for it.
    pub fn is_neutral(self) -> bool {
        self == Self::NEUTRAL
    }

    /// The tint with its values brought into range, as [`new`](Self::new) does; for one that came
    /// from outside the crate's constructor, such as a file.
    fn clamped(self) -> Self {
        Self::new(self.temperature, self.brightness)
    }

    /// The gamma ramps of `size` entries each, red then green then blue, as the protocol's table.
    /// Empty for a `size` of 0.
    pub(crate) fn table(self, size: u32) -> Vec<u16> {
        let tint = self.clamped();
        let [red, green, blue] = multipliers(tint.temperature);
        let last = f64::from(size.saturating_sub(1).max(1));
        let mut table = Vec::with_capacity(usize::try_from(size).unwrap_or_default() * 3);
        for channel in [red, green, blue] {
            for index in 0..size {
                let level = f64::from(index) / last * channel * f64::from(tint.brightness);
                table.push(to_u16(level));
            }
        }
        table
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to the range of u16 first"
)]
fn to_u16(level: f64) -> u16 {
    (level.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16
}

/// How much of each channel stays at `kelvin`, 0 to 1, relative to the neutral temperature, so
/// that 6500 K is exactly 1 for all three. The approximation of a black body's colour is Tanner
/// Helland's, fitted to Mitchell Charity's table.
fn multipliers(kelvin: u32) -> [f64; 3] {
    let at = |kelvin: u32| {
        let t = f64::from(kelvin) / 100.0;
        let red = if t <= 66.0 {
            255.0
        } else {
            329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2)
        };
        let green = if t <= 66.0 {
            99.470_802_586_1 * t.ln() - 161.119_568_166_1
        } else {
            288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2)
        };
        let blue = if t >= 66.0 {
            255.0
        } else if t <= 19.0 {
            0.0
        } else {
            138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7
        };
        [red, green, blue].map(|channel: f64| channel.clamp(0.0, 255.0))
    };
    let wanted = at(kelvin);
    let neutral = at(NEUTRAL_TEMPERATURE);
    [0, 1, 2].map(|channel| {
        let reference = neutral.get(channel).copied().unwrap_or(255.0);
        let value = wanted.get(channel).copied().unwrap_or(255.0);
        (value / reference).clamp(0.0, 1.0)
    })
}

/// Which outputs a gamma action is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GammaTarget {
    /// Every output, the ones that appear later included.
    All,
    /// One output, which keeps what it was given whatever `All` says.
    Output(OutputId),
}

/// The tints windows have asked for: one for every output, and overrides for single outputs.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct GammaDemand {
    /// What every output without an override gets.
    pub(crate) all: Option<Tint>,
    /// An output's own tint; `None` is an override to no tint, whatever `all` says.
    pub(crate) outputs: BTreeMap<OutputId, Option<Tint>>,
}

impl GammaDemand {
    /// The tint `output` is to have; `None` for none: no gamma control is held for it.
    pub(crate) fn tint_for(&self, output: &OutputId) -> Option<Tint> {
        self.outputs
            .get(output)
            .copied()
            .unwrap_or(self.all)
            .filter(|tint| !tint.is_neutral())
    }

    /// Whether no output is to have a tint: nothing needs a gamma control.
    pub(crate) fn is_empty(&self) -> bool {
        self.all.is_none_or(Tint::is_neutral)
            && self
                .outputs
                .values()
                .all(|tint| tint.is_none_or(Tint::is_neutral))
    }

    /// Puts `tint` on `target`; `None` takes it off.
    pub(crate) fn set(&mut self, target: GammaTarget, tint: Option<Tint>) {
        match target {
            GammaTarget::All => self.all = tint,
            GammaTarget::Output(id) => {
                self.outputs.insert(id, tint);
            }
        }
    }

    /// Takes every tint off.
    pub(crate) fn clear(&mut self) {
        self.all = None;
        self.outputs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> OutputId {
        OutputId(name.into())
    }

    #[test]
    fn the_neutral_tint_is_the_identity_ramp() {
        let table = Tint::NEUTRAL.table(4);
        assert_eq!(
            table,
            [
                0, 21845, 43690, 65535, 0, 21845, 43690, 65535, 0, 21845, 43690, 65535
            ]
        );
    }

    #[test]
    fn a_warm_tint_takes_blue_and_then_green_out() {
        let table = Tint::new(3500, 1.0).table(256);
        let ends: Vec<u16> = table
            .chunks(256)
            .map(|channel| channel.last().copied().unwrap())
            .collect();
        let [red, green, blue] = ends[..] else {
            panic!("three channels");
        };
        assert_eq!(red, u16::MAX);
        assert!(green < red && blue < green, "{ends:?}");
    }

    #[test]
    fn a_cool_tint_takes_red_out() {
        let table = Tint::new(9000, 1.0).table(256);
        let ends: Vec<u16> = table
            .chunks(256)
            .map(|channel| channel.last().copied().unwrap())
            .collect();
        assert!(ends[0] < ends[2], "{ends:?}");
        assert_eq!(ends[2], u16::MAX);
    }

    #[test]
    fn brightness_scales_every_channel() {
        let table = Tint::new(NEUTRAL_TEMPERATURE, 0.5).table(256);
        for channel in table.chunks(256) {
            let top = channel.last().copied().unwrap();
            assert!((i32::from(top) - 32768).abs() <= 1, "{top}");
            assert!(channel.windows(2).all(|pair| pair[0] <= pair[1]));
        }
    }

    #[test]
    fn values_out_of_range_are_brought_in() {
        assert_eq!(Tint::new(10, 0.0).temperature, 1000);
        assert_eq!(Tint::new(10, 0.0).brightness, 0.1);
        assert_eq!(Tint::new(90_000, 7.0).temperature, 10_000);
        assert_eq!(Tint::new(90_000, 7.0).brightness, 1.0);
        assert_eq!(Tint::new(6500, f32::NAN), Tint::NEUTRAL);
    }

    #[test]
    fn a_ramp_of_size_zero_or_one_is_well_formed() {
        assert_eq!(Tint::new(3500, 1.0).table(0), Vec::<u16>::new());
        assert_eq!(Tint::new(3500, 1.0).table(1).len(), 3);
    }

    #[test]
    fn an_override_beats_all_and_none_takes_the_tint_off() {
        let warm = Tint::new(3500, 1.0);
        let mut demand = GammaDemand::default();
        assert!(demand.is_empty());
        demand.set(GammaTarget::All, Some(warm));
        assert_eq!(demand.tint_for(&id("DP-1")), Some(warm));
        let dim = Tint::new(6500, 0.5);
        demand.set(GammaTarget::Output(id("DP-1")), Some(dim));
        demand.set(GammaTarget::Output(id("DP-2")), None);
        assert_eq!(demand.tint_for(&id("DP-1")), Some(dim));
        assert_eq!(demand.tint_for(&id("DP-2")), None);
        assert_eq!(demand.tint_for(&id("eDP-1")), Some(warm));
        demand.clear();
        assert!(demand.is_empty());
    }

    #[test]
    fn a_neutral_tint_wants_no_control() {
        let mut demand = GammaDemand::default();
        demand.set(GammaTarget::All, Some(Tint::NEUTRAL));
        assert!(demand.is_empty());
        assert_eq!(demand.tint_for(&id("DP-1")), None);
    }
}
