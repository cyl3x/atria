//! The low-battery warning: which of the levels windows want the charge has fallen below, and
//! which of them it has already been told about.

use crate::state::{Charge, ChargeState};

/// How far above a level the charge must rise, while it discharges, for the level to warn again:
/// a gauge that wobbles around a level is one crossing, not one per dip.
const MARGIN: f64 = 0.02;

/// One run's memory of which levels have been warned about. A run starts without any: a level
/// first wanted, or the first reading, finds the battery already low and warns once.
#[derive(Debug, Default)]
pub(crate) struct Warnings {
    /// The wanted levels, as fractions from 0 to 1, with whether each has fired and not been
    /// re-armed.
    levels: Vec<(f64, bool)>,
}

impl Warnings {
    /// Takes the levels the windows want now and the computer's battery as read now (`None`
    /// without one), and returns the level to warn about: the lowest one the charge fell below
    /// while discharging since it was last armed.
    ///
    /// A level re-arms once the battery charges or its charge is [`MARGIN`] above it; a level that
    /// is new is armed, so a discharging battery already below it warns at once.
    pub(crate) fn update(&mut self, wanted: &[f64], battery: Option<&Charge>) -> Option<f64> {
        let charge = battery.map(|battery| battery.percentage.clamp(0.0, 100.0) / 100.0);
        let state = battery.map(|battery| battery.state);
        self.levels = wanted
            .iter()
            .filter(|level| level.is_finite())
            .map(|&level| {
                let fired = self
                    .levels
                    .iter()
                    .find(|(known, _)| (known - level).abs() < f64::EPSILON)
                    .is_some_and(|(_, fired)| *fired);
                (level, fired)
            })
            .collect();
        let charge = charge?;
        let mut lowest: Option<f64> = None;
        for (level, fired) in &mut self.levels {
            if charge >= *level + MARGIN || state == Some(ChargeState::Charging) {
                *fired = false;
            } else if charge < *level && state == Some(ChargeState::Discharging) && !*fired {
                *fired = true;
                lowest = Some(lowest.map_or(*level, |lowest| lowest.min(*level)));
            }
        }
        lowest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::WarningLevel;

    fn battery(percentage: f64, state: ChargeState) -> Charge {
        Charge {
            percentage,
            state,
            time_to_empty: None,
            time_to_full: None,
            energy_rate: 0.0,
            energy: 0.0,
            energy_full: 0.0,
            health: 1.0,
            icon_name: String::new(),
            warning_level: WarningLevel::None,
        }
    }

    fn discharging(percentage: f64) -> Charge {
        battery(percentage, ChargeState::Discharging)
    }

    /// A warnings value that has seen a battery at 50 % wanting `levels`.
    fn started(levels: &[f64]) -> Warnings {
        let mut warnings = Warnings::default();
        assert_eq!(warnings.update(levels, Some(&discharging(50.0))), None);
        warnings
    }

    #[test]
    fn crossing_a_level_warns_once() {
        let mut warnings = started(&[0.2]);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(25.0))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(19.0))), Some(0.2));
        assert_eq!(warnings.update(&[0.2], Some(&discharging(18.0))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(10.0))), None);
    }

    #[test]
    fn charging_or_rising_a_margin_above_re_arms_the_level() {
        let mut warnings = started(&[0.2]);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(19.0))), Some(0.2));
        let charging = battery(19.0, ChargeState::Charging);
        assert_eq!(warnings.update(&[0.2], Some(&charging)), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(18.0))), Some(0.2));

        assert_eq!(warnings.update(&[0.2], Some(&discharging(23.0))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(19.0))), Some(0.2));
    }

    #[test]
    fn a_charge_that_wobbles_around_a_level_warns_once() {
        let mut warnings = started(&[0.2]);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(19.8))), Some(0.2));
        assert_eq!(warnings.update(&[0.2], Some(&discharging(20.1))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(19.9))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(21.9))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(19.9))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(23.0))), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(19.0))), Some(0.2));
    }

    #[test]
    fn a_charge_between_a_level_and_its_margin_does_not_warn() {
        let mut warnings = started(&[0.1]);
        assert_eq!(warnings.update(&[0.1], Some(&discharging(12.0))), None);
        assert_eq!(warnings.update(&[0.1], Some(&discharging(10.0))), None);
        assert_eq!(warnings.update(&[0.1], Some(&discharging(9.0))), Some(0.1));
    }

    #[test]
    fn no_warning_while_charging() {
        let mut warnings = started(&[0.2]);
        let charging = battery(10.0, ChargeState::Charging);
        assert_eq!(warnings.update(&[0.2], Some(&charging)), None);
        let full = battery(10.0, ChargeState::Full);
        assert_eq!(warnings.update(&[0.2], Some(&full)), None);
    }

    #[test]
    fn two_levels_crossed_at_once_warn_with_the_lowest() {
        let mut warnings = started(&[0.2, 0.1]);
        assert_eq!(
            warnings.update(&[0.2, 0.1], Some(&discharging(9.0))),
            Some(0.1)
        );
        assert_eq!(warnings.update(&[0.2, 0.1], Some(&discharging(8.0))), None);
    }

    #[test]
    fn a_lower_level_warns_after_a_higher_one() {
        let mut warnings = started(&[0.2, 0.1]);
        assert_eq!(
            warnings.update(&[0.2, 0.1], Some(&discharging(19.0))),
            Some(0.2)
        );
        assert_eq!(
            warnings.update(&[0.2, 0.1], Some(&discharging(9.0))),
            Some(0.1)
        );
    }

    #[test]
    fn without_levels_there_is_no_warning() {
        let mut warnings = started(&[0.2]);
        assert_eq!(warnings.update(&[], Some(&discharging(5.0))), None);
        assert_eq!(warnings.update(&[], None), None);
    }

    #[test]
    fn a_battery_already_low_at_the_first_reading_warns_once_with_the_lowest_level() {
        let mut warnings = Warnings::default();
        assert_eq!(
            warnings.update(&[0.2, 0.1], Some(&discharging(15.0))),
            Some(0.2)
        );
        assert_eq!(
            warnings.update(&[0.2, 0.1], Some(&discharging(5.0))),
            Some(0.1)
        );
        assert_eq!(warnings.update(&[0.2, 0.1], Some(&discharging(4.0))), None);

        let mut warnings = Warnings::default();
        assert_eq!(
            warnings.update(&[0.2, 0.1], Some(&discharging(5.0))),
            Some(0.1)
        );
        assert_eq!(warnings.update(&[0.2, 0.1], Some(&discharging(4.0))), None);
    }

    #[test]
    fn a_battery_already_low_while_charging_does_not_warn() {
        let mut warnings = Warnings::default();
        let charging = battery(5.0, ChargeState::Charging);
        assert_eq!(warnings.update(&[0.2], Some(&charging)), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(5.0))), Some(0.2));
    }

    #[test]
    fn levels_wanted_before_the_first_reading_warn_when_it_comes() {
        let mut warnings = Warnings::default();
        assert_eq!(warnings.update(&[0.2], None), None);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(15.0))), Some(0.2));
    }

    #[test]
    fn a_level_wanted_later_warns_once_while_the_battery_is_below_it() {
        let mut warnings = started(&[]);
        assert_eq!(warnings.update(&[0.2], Some(&discharging(15.0))), Some(0.2));
        assert_eq!(warnings.update(&[0.2], Some(&discharging(14.0))), None);
        assert_eq!(warnings.update(&[0.2, 0.1], Some(&discharging(14.0))), None);
        assert_eq!(
            warnings.update(&[0.2, 0.1], Some(&discharging(9.0))),
            Some(0.1)
        );
    }

    #[test]
    fn a_computer_without_a_battery_has_nothing_to_warn_about() {
        let mut warnings = Warnings::default();
        assert_eq!(warnings.update(&[0.2], None), None);
    }
}
