//! `Path` commands as text, from numbers that are untrusted: a config computes them.

/// The most values a sparkline draws; of more, the last ones.
pub(crate) const MAX_POINTS: usize = 1024;

/// Coordinates and radii beyond this are clamped: the renderers work in `f32`.
const LIMIT: f64 = 1.0e6;

/// A coordinate within the limit; `None` for NaN.
fn coordinate(value: f64) -> Option<f64> {
    (!value.is_nan()).then(|| value.clamp(-LIMIT, LIMIT))
}

/// The commands' number: up to two decimals, no trailing zeros.
fn push(out: &mut String, value: f64) {
    let text = format!("{value:.2}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    out.push_str(if text == "-0" { "0" } else { text });
}

fn push_point(out: &mut String, command: char, x: f64, y: f64) {
    if !out.is_empty() {
        out.push(' ');
    }
    out.push(command);
    out.push(' ');
    push(out, x);
    out.push(' ');
    push(out, y);
}

/// An arc of the circle at (`x`, `y`) from `start` degrees over `sweep` degrees, which runs
/// clockwise on screen when positive. Empty for a radius that isn't positive, a zero sweep or
/// anything that isn't a number; a sweep of a whole turn or more is one turn, drawn as two halves.
pub(crate) fn arc(x: f64, y: f64, radius: f64, start: f64, sweep: f64) -> String {
    let (Some(x), Some(y), Some(radius)) = (coordinate(x), coordinate(y), coordinate(radius))
    else {
        return String::new();
    };
    if radius <= 0.0 || !start.is_finite() || !sweep.is_finite() || sweep == 0.0 {
        return String::new();
    }
    let sweep = sweep.clamp(-360.0, 360.0);
    let halves = if sweep.abs() > 180.0 { 2 } else { 1 };
    let direction = if sweep > 0.0 { " 0 0 1 " } else { " 0 0 0 " };
    let step = sweep / f64::from(halves);
    let at = |index: u8| {
        let angle = (start + step * f64::from(index)).to_radians();
        (x + radius * angle.cos(), y + radius * angle.sin())
    };
    let mut out = String::new();
    let (first_x, first_y) = at(0);
    push_point(&mut out, 'M', first_x, first_y);
    for index in 1..=halves {
        let (end_x, end_y) = at(index);
        out.push_str(" A ");
        push(&mut out, radius);
        out.push(' ');
        push(&mut out, radius);
        out.push_str(direction);
        push(&mut out, end_x);
        out.push(' ');
        push(&mut out, end_y);
    }
    out
}

/// The points of the line through `values`, left to right across `width`, `min` at the bottom of
/// `height` and `max` at the top. `None` for nothing to draw: no values, a box that isn't
/// positive, or `min` not below `max`. A NaN draws at `min`; one value is a line across.
fn points(values: &[f64], width: f64, height: f64, min: f64, max: f64) -> Option<Vec<(f64, f64)>> {
    let (width, height) = (coordinate(width)?, coordinate(height)?);
    if width <= 0.0 || height <= 0.0 || !min.is_finite() || !max.is_finite() || min >= max {
        return None;
    }
    let values = values.get(values.len().saturating_sub(MAX_POINTS)..)?;
    let y = |value: f64| {
        let value = if value.is_nan() {
            min
        } else {
            value.clamp(min, max)
        };
        height * (1.0 - (value - min) / (max - min))
    };
    match values {
        [] => None,
        [only] => Some(vec![(0.0, y(*only)), (width, y(*only))]),
        _ => {
            let last = f64::from(u32::try_from(values.len() - 1).ok()?);
            Some(
                values
                    .iter()
                    .zip(0_u32..)
                    .map(|(value, index)| (width * f64::from(index) / last, y(*value)))
                    .collect(),
            )
        }
    }
}

/// The line through `values`; see [`points`].
pub(crate) fn sparkline(values: &[f64], width: f64, height: f64, min: f64, max: f64) -> String {
    let mut out = String::new();
    for (index, (x, y)) in points(values, width, height, min, max)
        .iter()
        .flatten()
        .enumerate()
    {
        push_point(&mut out, if index == 0 { 'M' } else { 'L' }, *x, *y);
    }
    out
}

/// The line through `values`, closed down to the bottom of `height`.
pub(crate) fn sparkline_area(
    values: &[f64],
    width: f64,
    height: f64,
    min: f64,
    max: f64,
) -> String {
    let Some(points) = points(values, width, height, min, max) else {
        return String::new();
    };
    let (Some((first, _)), Some((last, _))) = (points.first(), points.last()) else {
        return String::new();
    };
    let bottom = coordinate(height).unwrap_or(0.0);
    let mut out = String::new();
    push_point(&mut out, 'M', *first, bottom);
    for (x, y) in &points {
        push_point(&mut out, 'L', *x, *y);
    }
    push_point(&mut out, 'L', *last, bottom);
    out.push_str(" Z");
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_quarter_turn_runs_clockwise_from_east_to_south() {
        assert_eq!(arc(10.0, 10.0, 5.0, 0.0, 90.0), "M 15 10 A 5 5 0 0 1 10 15");
    }

    #[test]
    fn a_negative_sweep_runs_the_other_way() {
        assert_eq!(arc(10.0, 10.0, 5.0, 0.0, -90.0), "M 15 10 A 5 5 0 0 0 10 5");
    }

    #[test]
    fn the_start_angle_places_the_arc() {
        assert_eq!(
            arc(0.0, 0.0, 10.0, -90.0, 90.0),
            "M 0 -10 A 10 10 0 0 1 10 0"
        );
    }

    #[test]
    fn a_sweep_beyond_half_a_turn_is_two_arcs() {
        assert_eq!(
            arc(0.0, 0.0, 10.0, 0.0, 270.0),
            "M 10 0 A 10 10 0 0 1 -7.07 7.07 A 10 10 0 0 1 0 -10"
        );
    }

    #[test]
    fn a_whole_turn_or_more_is_a_circle() {
        let circle = "M 10 0 A 10 10 0 0 1 -10 0 A 10 10 0 0 1 10 0";
        assert_eq!(arc(0.0, 0.0, 10.0, 0.0, 360.0), circle);
        assert_eq!(arc(0.0, 0.0, 10.0, 0.0, 720.0), circle);
        assert_eq!(
            arc(0.0, 0.0, 10.0, 0.0, -360.0),
            "M 10 0 A 10 10 0 0 0 -10 0 A 10 10 0 0 0 10 0"
        );
    }

    #[test]
    fn nothing_to_draw_is_empty() {
        assert_eq!(arc(0.0, 0.0, 10.0, 0.0, 0.0), "");
        assert_eq!(arc(0.0, 0.0, 0.0, 0.0, 90.0), "");
        assert_eq!(arc(0.0, 0.0, -1.0, 0.0, 90.0), "");
        assert_eq!(arc(f64::NAN, 0.0, 1.0, 0.0, 90.0), "");
        assert_eq!(arc(0.0, 0.0, 1.0, f64::NAN, 90.0), "");
        assert_eq!(arc(0.0, 0.0, 1.0, 0.0, f64::INFINITY), "");
    }

    #[test]
    fn huge_numbers_are_clamped() {
        assert_eq!(
            arc(f64::INFINITY, 0.0, 1.0e300, 0.0, 90.0),
            "M 2000000 0 A 1000000 1000000 0 0 1 1000000 1000000"
        );
    }

    #[test]
    fn a_line_is_spread_across_the_width_between_min_and_max() {
        assert_eq!(
            sparkline(&[0.0, 0.5, 1.0], 20.0, 10.0, 0.0, 1.0),
            "M 0 10 L 10 5 L 20 0"
        );
    }

    #[test]
    fn values_beyond_the_range_are_clamped_and_a_nan_is_the_minimum() {
        assert_eq!(
            sparkline(&[-5.0, 7.0, f64::NAN, f64::INFINITY], 3.0, 10.0, 0.0, 1.0),
            "M 0 10 L 1 0 L 2 10 L 3 0"
        );
    }

    #[test]
    fn one_value_is_a_flat_line_and_none_is_empty() {
        assert_eq!(sparkline(&[0.25], 8.0, 4.0, 0.0, 1.0), "M 0 3 L 8 3");
        assert_eq!(sparkline(&[], 8.0, 4.0, 0.0, 1.0), "");
        assert_eq!(sparkline_area(&[], 8.0, 4.0, 0.0, 1.0), "");
    }

    #[test]
    fn a_box_or_range_that_is_not_one_draws_nothing() {
        for (width, height, min, max) in [
            (0.0, 4.0, 0.0, 1.0),
            (8.0, -4.0, 0.0, 1.0),
            (f64::NAN, 4.0, 0.0, 1.0),
            (8.0, 4.0, 1.0, 1.0),
            (8.0, 4.0, 1.0, 0.0),
            (8.0, 4.0, f64::NEG_INFINITY, 1.0),
            (8.0, 4.0, 0.0, f64::NAN),
        ] {
            assert_eq!(sparkline(&[0.5, 0.5], width, height, min, max), "");
        }
    }

    #[test]
    fn the_area_closes_down_to_the_baseline() {
        assert_eq!(
            sparkline_area(&[0.0, 1.0], 10.0, 4.0, 0.0, 1.0),
            "M 0 4 L 0 4 L 10 0 L 10 4 Z"
        );
        assert_eq!(
            sparkline_area(&[1.0], 10.0, 4.0, 0.0, 1.0),
            "M 0 4 L 0 0 L 10 0 L 10 4 Z"
        );
    }

    #[test]
    fn only_the_last_values_are_drawn() {
        let values = vec![0.0; MAX_POINTS + 10];
        assert_eq!(
            sparkline(&values, 1.0, 1.0, 0.0, 1.0)
                .matches(['M', 'L'])
                .count(),
            MAX_POINTS
        );
    }

    proptest! {
        #[test]
        fn a_line_has_a_point_per_value_inside_the_box(
            values in prop::collection::vec(prop::num::f64::ANY, 0..3000),
            width in -10.0_f64..2.0e6,
            height in -10.0_f64..2.0e6,
            min in -100.0_f64..100.0,
            max in -100.0_f64..100.0,
        ) {
            let line = sparkline(&values, width, height, min, max);
            let area = sparkline_area(&values, width, height, min, max);
            let drawn = if values.len() == 1 { 2 } else { values.len().min(MAX_POINTS) };
            let numbers: Vec<f64> = line
                .split(' ')
                .filter(|word| !matches!(*word, "M" | "L" | ""))
                .map(|word| word.parse().unwrap())
                .collect();
            if line.is_empty() {
                prop_assert!(area.is_empty());
            } else {
                prop_assert_eq!(numbers.len(), drawn * 2);
                for pair in numbers.chunks(2) {
                    // the commands round to two decimals
                    prop_assert!((0.0..=width.min(LIMIT) + 0.01).contains(&pair[0]));
                    prop_assert!((0.0..=height.min(LIMIT) + 0.01).contains(&pair[1]));
                }
                prop_assert!(area.len() < 40 * (MAX_POINTS + 4));
            }
        }

        #[test]
        fn an_arc_is_bounded_whatever_it_is_given(
            x in prop::num::f64::ANY,
            y in prop::num::f64::ANY,
            radius in prop::num::f64::ANY,
            start in prop::num::f64::ANY,
            sweep in prop::num::f64::ANY,
        ) {
            prop_assert!(arc(x, y, radius, start, sweep).len() < 200);
        }
    }
}
