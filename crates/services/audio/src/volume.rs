//! Volumes: PipeWire's linear values per channel, the cubic scale people expect, and the rules for
//! changing them. Where a volume is written is the model's.
//!
//! # Notes
//!
//! - **Where volume lives:** on the device's `Route` param when the node has `device.id` and
//!   `card.profile.device`, isn't a pro-audio node (`device.profile.pro`), and the device has a
//!   route with a volume for that card profile device; otherwise on the node's `Props`
//!   (`channelVolumes`). The published volume comes from the node's `Props` either way.
//! - **Values per channel;** volumes with a channel map of another length are ignored. The
//!   published volume is the channels' mean; setting it scales every channel by the same factor,
//!   keeping the balance. A write never carries a channel map: PipeWire would take it as the
//!   node's new one.
//! - **Cubic scale:** read `cbrt(linear)`, write `v³`. Volumes set by an action are clamped to
//!   `0.0..=1.5`, as pavucontrol allows; a NaN is ignored.
//! - **Writes:** route writes set `save = true`. After a route write the device is read again
//!   before the next write to it: PipeWire holds the service's requests until the exporting client
//!   has handled the write, so the sync sent after it returns after the device's info, and when
//!   that info shows changed routes, after their enumeration too. A write that changed nothing
//!   brings no info, and the sync alone ends the wait. Meanwhile volume and mute writes queue, the
//!   latest of each kind kept, and an action that arrives once the device is read replaces the
//!   value of its kind still queued; a mute compared against routes not read again would be
//!   skipped wrongly. A request that differs from the route's volume by
//!   less than its `volumeStep` (in the cubic scale, like the volumes) becomes one step from the
//!   current volume towards it, clamped to the usual range, so configs that step the volume by 1 %
//!   still move a headset with 16 levels; a write that then changes no channel by a step (clamped
//!   at the top) is skipped, and so is one of the value already reported: the device can't
//!   represent the first, and the second changes nothing. A write to silence is always written.

/// The highest volume an action sets, as pavucontrol and `wpctl set-volume -l 1.5` allow.
pub(crate) const MAX_VOLUME: f32 = 1.5;

/// How far below a whole volume step a change may fall, from float rounding, and still count as it.
const STEP_TOLERANCE: f32 = 1e-4;

/// The cubic volume of PipeWire's linear one: 0.5 sounds half as loud, at an eighth of the
/// amplitude.
pub(crate) fn from_linear(linear: f32) -> f32 {
    linear.cbrt()
}

/// PipeWire's linear volume of a cubic one.
pub(crate) fn to_linear(volume: f32) -> f32 {
    volume.powi(3)
}

/// The volume an action asks for, within `0.0..=MAX_VOLUME`; `None` for NaN.
pub(crate) fn clamped(volume: f32) -> Option<f32> {
    (!volume.is_nan()).then(|| volume.clamp(0.0, MAX_VOLUME))
}

/// A node's or route's volume per channel, on the cubic scale.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Channels {
    volumes: Vec<f32>,
}

impl Channels {
    /// Reads PipeWire's linear `channelVolumes`.
    ///
    /// `None` without volumes, or when a non-empty channel map has another length than the
    /// volumes: which volume belongs to which channel is unknown then.
    pub(crate) fn read(linear: &[f32], positions: Option<&[u32]>) -> Option<Self> {
        let mismatched = positions.is_some_and(|map| !map.is_empty() && map.len() != linear.len());
        (!linear.is_empty() && !mismatched).then(|| Self {
            volumes: linear.iter().copied().map(from_linear).collect(),
        })
    }

    /// The volume per channel, cubic.
    pub(crate) fn volumes(&self) -> &[f32] {
        &self.volumes
    }

    /// The mean of the channels' volumes.
    pub(crate) fn volume(&self) -> f32 {
        let sum: f32 = self.volumes.iter().sum();
        // SPA carries at most 64 channels
        sum / f32::from(u16::try_from(self.volumes.len()).unwrap_or(u16::MAX))
    }

    /// The volumes per channel whose mean is `volume`, each channel scaled by the same factor so
    /// the balance stays. From silence, every channel gets `volume`. No channel leaves
    /// `0.0..=MAX_VOLUME`.
    pub(crate) fn scaled(&self, volume: f32) -> Vec<f32> {
        let current = self.volume();
        if current <= 0.0 {
            return vec![volume; self.volumes.len()];
        }
        let factor = volume / current;
        self.volumes
            .iter()
            .map(|channel| (channel * factor).clamp(0.0, MAX_VOLUME))
            .collect()
    }
}

/// The cubic volume to write when `target` is asked of a device at `current`.
///
/// A device can't represent a change below its `step` (in cubic units, like the volumes), so a
/// smaller request moves the volume one step towards `target` instead, within `0.0..=MAX_VOLUME`.
/// Silence, an unchanged volume and a device without a step are written as asked.
pub(crate) fn stepped(current: f32, target: f32, step: Option<f32>) -> f32 {
    let Some(step) = step else {
        return target;
    };
    let change = target - current;
    if target == 0.0 || change == 0.0 || change.abs() >= step {
        return target;
    }
    (current + step.copysign(change)).clamp(0.0, MAX_VOLUME)
}

/// Whether writing the cubic volumes `target` over `current` changes what a device reports.
///
/// A device sends no event for a change below its volume step, so a write that waits for one
/// would wait forever. A channel counts when it changes by at least `step`, or changes to silence;
/// without a step, any change counts; a change within `STEP_TOLERANCE` of a whole step counts as
/// one, since the cube root and the per-channel scaling blur a step by float rounding.
/// [`stepped`] raises a smaller request to one step first, so only a clamped one can still fail
/// this.
#[expect(
    clippy::float_cmp,
    reason = "an exact match is a write of the value the device already reports"
)]
pub(crate) fn significant(current: &[f32], target: &[f32], step: Option<f32>) -> bool {
    if current.len() != target.len() {
        return true;
    }
    current.iter().zip(target).any(|(&current, &target)| {
        target != current
            && (target == 0.0
                || step.is_none_or(|step| (target - current).abs() >= step - STEP_TOLERANCE))
    })
}

#[cfg(test)]
mod tests {
    use pipewire::spa::sys as spa;

    use super::*;

    const FL: u32 = spa::SPA_AUDIO_CHANNEL_FL;
    const FR: u32 = spa::SPA_AUDIO_CHANNEL_FR;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn reading_takes_the_cube_root_and_writing_cubes() {
        assert!(close(from_linear(0.074_088), 0.42));
        assert!(close(to_linear(0.42), 0.074_088));
        assert!(close(from_linear(to_linear(1.3)), 1.3));
        assert_eq!(from_linear(0.0), 0.0);
        assert_eq!(to_linear(1.0), 1.0);
    }

    #[test]
    fn commands_are_clamped_and_nan_is_refused() {
        assert_eq!(clamped(-0.2), Some(0.0));
        assert_eq!(clamped(0.42), Some(0.42));
        assert_eq!(clamped(7.0), Some(MAX_VOLUME));
        assert_eq!(clamped(f32::INFINITY), Some(MAX_VOLUME));
        assert_eq!(clamped(f32::NAN), None);
    }

    #[test]
    fn volumes_and_a_map_of_another_length_are_refused() {
        assert_eq!(Channels::read(&[1.0, 1.0], Some(&[FL])), None);
        assert_eq!(Channels::read(&[], None), None);
        assert!(Channels::read(&[1.0, 1.0], None).is_some());
        assert!(
            Channels::read(&[1.0, 1.0], Some(&[])).is_some(),
            "an empty map says nothing"
        );
        let channels = Channels::read(&[0.008, 1.0], Some(&[FR, FL])).unwrap();
        assert!(close(channels.volumes()[0], 0.2));
        assert!(close(channels.volumes()[1], 1.0));
    }

    #[test]
    fn the_volume_is_the_mean_of_the_channels() {
        let channels = Channels::read(&[to_linear(0.2), to_linear(0.6)], None).unwrap();
        assert!(close(channels.volume(), 0.4));
    }

    #[test]
    fn setting_a_volume_keeps_the_balance() {
        let channels = Channels::read(&[to_linear(0.2), to_linear(0.6)], None).unwrap();
        let scaled = channels.scaled(0.8);
        assert!(close(scaled[0], 0.4));
        assert!(close(scaled[1], 1.2));

        let silent = Channels::read(&[0.0, 0.0], None).unwrap();
        assert_eq!(silent.scaled(0.5), [0.5, 0.5]);
        assert_eq!(channels.scaled(0.0), [0.0, 0.0]);
    }

    #[test]
    fn a_scaled_channel_stays_within_the_maximum() {
        let channels = Channels::read(&[to_linear(0.2), to_linear(1.0)], None).unwrap();
        let scaled = channels.scaled(MAX_VOLUME);
        assert!(close(scaled[0], 0.5));
        assert_eq!(scaled[1], MAX_VOLUME);
    }

    #[test]
    fn a_request_below_the_step_moves_one_step() {
        let step = Some(0.0625);
        assert!(close(stepped(0.5, 0.51, step), 0.5625));
        assert!(close(stepped(0.5, 0.49, step), 0.4375));
        assert_eq!(stepped(0.03, 0.02, step), 0.0);
        assert_eq!(stepped(0.03, 0.0, step), 0.0);
        assert_eq!(stepped(1.49, 1.5, step), MAX_VOLUME);
        assert_eq!(stepped(0.5, 0.5, step), 0.5);
        assert_eq!(stepped(0.5, 0.7, step), 0.7);
        assert_eq!(stepped(0.5, 0.51, None), 0.51);
    }

    #[test]
    fn changes_below_the_volume_step_are_not_significant() {
        let step = Some(0.01);
        assert!(!significant(&[0.5, 0.5], &[0.505, 0.5], step));
        assert!(significant(&[0.5, 0.5], &[0.5, 0.52], step));
        // silence is reached even from just above it
        assert!(significant(&[0.004, 0.004], &[0.0, 0.0], step));
        // writing what the device reports changes nothing, not even at silence
        assert!(!significant(&[0.0, 0.0], &[0.0, 0.0], step));
        assert!(!significant(&[0.3], &[0.3], None));
        // without a step, every change counts
        assert!(significant(&[0.5], &[0.500_01], None));
        assert!(significant(&[0.5], &[0.5, 0.5], step));
    }
}
