//! Conversions between logical and physical sizes, and into the number types the protocols take.

use std::ops::RangeInclusive;

/// The scales the platform renders at. From 0.5, every logical pixel keeps a buffer pixel; up to 8,
/// a full-HD-wide surface fits the 16384-pixel buffers GL drivers commonly allow.
const SCALES: RangeInclusive<f64> = 0.5..=8.0;

/// `scale` as a compositor reports it, if the platform can render at it; `None` for 0, NaN, and
/// scales too small or too large to be meant.
pub(crate) fn valid_scale(scale: f64) -> Option<f64> {
    SCALES.contains(&scale).then_some(scale)
}

/// `logical × scale`, rounded: the buffer size for a logical size.
pub(crate) fn to_physical(logical: u32, scale: f64) -> u32 {
    round_u32(f64::from(logical) * scale)
}

/// The logical size to tell Slint so its software renderer draws `physical` pixels: it truncates
/// `logical × scale`, which leaves the last row or column of a rounded-up buffer empty.
pub(crate) fn rendered_logical(physical: u32, scale: f32) -> f32 {
    let mut logical = to_f32(physical) / scale;
    // the division rounds down just often enough that the product truncates one short
    for _ in 0..2 {
        if rendered_physical(logical, scale) >= physical {
            break;
        }
        logical = logical.next_up();
    }
    logical
}

/// The size in pixels Slint's software renderer draws a window of `logical` size at.
pub(crate) fn rendered_physical(logical: f32, scale: f32) -> u32 {
    saturate_u32(f64::from(logical * scale))
}

/// The nearest whole number, saturating at `u32`'s bounds.
pub(crate) fn round_u32(value: f64) -> u32 {
    saturate_u32(value.round())
}

/// The smallest whole logical size that holds `size`.
pub(crate) fn ceil_u32(size: f32) -> u32 {
    saturate_u32(f64::from(size).ceil())
}

/// Wayland and EGL take sizes as `i32`.
pub(crate) fn to_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a float-to-int `as` saturates at the bounds and maps NaN to 0, which is the fallback wanted"
)]
fn saturate_u32(value: f64) -> u32 {
    value as u32
}

/// The nearest whole number, saturating at `i32`'s bounds: a logical position for the protocols.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a float-to-int `as` saturates at the bounds and maps NaN to 0, which is the fallback wanted"
)]
pub(crate) fn round_i32(value: f32) -> i32 {
    value.round() as i32
}

#[expect(
    clippy::cast_precision_loss,
    reason = "surface sizes stay far below 2^24, where f32 is exact"
)]
pub(crate) fn to_f32(value: u32) -> f32 {
    value as f32
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "scales are multiples of 1/120 and positions are surface coordinates: f32 holds them"
)]
pub(crate) fn narrow(value: f64) -> f32 {
    value as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_sizes_round_to_the_nearest_pixel() {
        assert_eq!(to_physical(100, 1.5), 150);
        assert_eq!(to_physical(101, 1.5), 152);
        assert_eq!(to_physical(33, 1.25), 41);
        assert_eq!(to_physical(1, 2.0), 2);
    }

    #[test]
    fn out_of_range_values_saturate() {
        assert_eq!(to_physical(u32::MAX, 2.0), u32::MAX);
        assert_eq!(to_physical(10, f64::NAN), 0);
        assert_eq!(ceil_u32(-3.0), 0);
        assert_eq!(ceil_u32(f32::INFINITY), u32::MAX);
        assert_eq!(to_i32(u32::MAX), i32::MAX);
        assert_eq!(round_i32(f32::MAX), i32::MAX);
        assert_eq!(round_i32(-2.5), -3);
        assert_eq!(round_i32(f32::NAN), 0);
    }

    #[test]
    fn scales_outside_what_a_compositor_means_are_refused() {
        assert_eq!(valid_scale(1.5), Some(1.5));
        assert_eq!(valid_scale(0.5), Some(0.5));
        assert_eq!(valid_scale(8.0), Some(8.0));
        assert_eq!(valid_scale(0.0), None);
        assert_eq!(valid_scale(1.0 / 120.0), None);
        assert_eq!(valid_scale(f64::from(u32::MAX) / 120.0), None);
        assert_eq!(valid_scale(f64::NAN), None);
    }

    #[test]
    fn the_software_renderer_draws_the_whole_buffer() {
        for scale in [0.5, 1.0, 1.25, 1.5, 2.0, 2.5, 8.0] {
            for logical in (1..=700).chain([1919, 1920, 2559, 3840]) {
                let physical = to_physical(logical, f64::from(scale));
                let told = rendered_logical(physical, scale);
                assert_eq!(
                    rendered_physical(told, scale),
                    physical,
                    "{logical} at {scale}"
                );
                assert!(
                    (told - to_f32(logical)).abs() < 1.0 / scale,
                    "{logical} at {scale}"
                );
            }
        }
    }

    #[test]
    fn content_sizes_round_up() {
        assert_eq!(ceil_u32(23.2), 24);
        assert_eq!(ceil_u32(24.0), 24);
    }
}
