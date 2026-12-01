//! What the `Shapes` global declares: its functions, which the UI thread answers at once.

use atria_core::definition::{Angle, Function, Length, Project, Query, View};

use crate::path;

/// Functions that answer the `commands` of a `Path`, for gauges, rings and graphs whose stroke,
/// fill and animation the config keeps. Set the `Path` to `fit: preserve`: the numbers are then
/// its logical pixels from its top left, and the stroke is not inset. A number that isn't one
/// gives an empty path or, for a sparkline's value, its `min`; one beyond a million is clamped.
/// Always there; nothing starts when a config imports `Shapes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "Shapes")]
pub struct ShapesView {}

/// What the service publishes: nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShapesState;

impl Project<ShapesState> for ShapesView {
    fn project(_state: &ShapesState, (): &()) -> Self {
        Self {}
    }
}

/// An arc of a circle, for rings, gauges and pie outlines. An angle of 0 points right and a
/// positive sweep runs clockwise (`-90deg` starts at the top). A sweep of a whole turn or more is
/// a full circle; a zero sweep, a radius that isn't positive, or a number that isn't one is an
/// empty path.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Arc {
    /// The circle's center, from the left.
    center_x: Length,
    /// The circle's center, from the top.
    center_y: Length,
    /// The circle's radius.
    radius: Length,
    /// Where the arc starts.
    start: Angle,
    /// How far it runs from there; negative runs counterclockwise.
    sweep: Angle,
}

/// A line through `values`, spread evenly from the left edge of `width` to its right edge, `min`
/// on the bottom of `height` and `max` on the top. Values outside the range are clamped to it and
/// a NaN is `min`. One value is a flat line across; no values, a `width` or `height` that isn't
/// positive, or a `min` that isn't below `max` is an empty path. Of more than 1024 values, the
/// last 1024 are drawn.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Sparkline {
    /// The values, oldest first.
    values: Vec<f64>,
    /// The width of the graph.
    width: Length,
    /// The height of the graph.
    height: Length,
    /// The value on the bottom.
    min: f64,
    /// The value on the top.
    max: f64,
}

/// The line of `sparkline`, closed down to the bottom of `height`, for a fill under the graph.
/// Empty where `sparkline` is.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct SparklineArea {
    /// The values, oldest first.
    values: Vec<f64>,
    /// The width of the graph.
    width: Length,
    /// The height of the graph.
    height: Length,
    /// The value on the bottom.
    min: f64,
    /// The value on the top.
    max: f64,
}

impl Function for Arc {
    fn answer(&self, (): &()) -> String {
        path::arc(
            self.center_x.0,
            self.center_y.0,
            self.radius.0,
            self.start.0,
            self.sweep.0,
        )
    }
}

impl Function for Sparkline {
    fn answer(&self, (): &()) -> String {
        path::sparkline(
            &self.values,
            self.width.0,
            self.height.0,
            self.min,
            self.max,
        )
    }
}

impl Function for SparklineArea {
    fn answer(&self, (): &()) -> String {
        path::sparkline_area(
            &self.values,
            self.width.0,
            self.height.0,
            self.min,
            self.max,
        )
    }
}
