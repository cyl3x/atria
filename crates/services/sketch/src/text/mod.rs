//! Text for annotations: layout, the box around it, rasterising and editing.
//!
//! Everything here is a plain function or machine over a `String` and its layout; the service
//! owns the elements and the history.

pub(crate) mod edit;
pub(crate) mod layout;
pub(crate) mod raster;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kurbo::{Point, Rect, Vec2};

use layout::{Fonts, TextLayout};

/// The most characters a text holds; the house's bound for user text (ADR 0033).
pub(crate) const MAX_CHARS: usize = atria_core::MAX_TEXT_CHARS;
/// The font size range a layout is made at, in logical pixels.
pub(crate) const SIZE_RANGE: (f64, f64) = (1.0, 4096.0);
/// The range of a scale factor's magnitude: a stretch beyond it is not a text.
const FACTOR_RANGE: (f64, f64) = (1.0e-3, 1.0e3);
/// The line height as a multiple of the font size.
pub(crate) const LINE_HEIGHT: f64 = 1.25;

/// The fonts every text of a service is laid out with.
pub(crate) type SharedFonts = Arc<Mutex<Fonts>>;

pub(crate) fn lock(fonts: &SharedFonts) -> MutexGuard<'_, Fonts> {
    fonts.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A text annotation: a laid-out text at a place, stretched by a scale.
///
/// The layout is made at `size`, so a text of another size is another `Text`.
#[derive(Debug, Clone)]
pub(crate) struct Text {
    pub layout: Arc<TextLayout>,
    /// The top-left corner of the text in layout space.
    pub origin: Point,
    pub scale: Vec2,
    pub size: f64,
    fonts: SharedFonts,
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.layout, &other.layout)
            && self.origin == other.origin
            && self.scale == other.scale
            && self.size == other.size
    }
}

impl Text {
    /// `content` laid out at `size`, which is kept within [`SIZE_RANGE`].
    pub(crate) fn new(
        fonts: &SharedFonts,
        content: &str,
        origin: Point,
        scale: Vec2,
        size: f64,
    ) -> Self {
        let size = layout::clamp_size(size);
        Self {
            layout: lock(fonts).layout(content, size),
            origin,
            scale,
            size,
            fonts: Arc::clone(fonts),
        }
    }

    pub(crate) fn content(&self) -> &str {
        self.layout.text()
    }

    /// The same text laid out at another size.
    pub(crate) fn with_size(&self, size: f64) -> Self {
        Self::new(&self.fonts, self.content(), self.origin, self.scale, size)
    }

    /// The same text at another place and stretch.
    pub(crate) fn placed(&self, origin: Point, scale: Vec2) -> Self {
        Self {
            origin,
            scale,
            ..self.clone()
        }
    }

    pub(crate) fn translated(&self, by: Vec2) -> Self {
        Self {
            origin: self.origin + by,
            ..self.clone()
        }
    }

    /// `None` when the origin, the scale or the size is not one a text can have.
    pub(crate) fn placement(&self) -> Option<Placement> {
        Placement::new(self.origin.x, self.origin.y, self.scale, self.size)
    }

    /// The box of the text alone, scaled: no padding.
    pub(crate) fn extent(&self) -> Rect {
        Rect::new(
            self.origin.x,
            self.origin.y,
            self.origin.x + self.layout.width() * self.scale.x,
            self.origin.y + self.layout.height() * self.scale.y,
        )
        .abs()
    }
}

/// Where a text sits: its top-left corner in layout space, the stretch that scales it, and its
/// font size.
///
/// A negative scale mirrors the text about its corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Placement {
    pub left: f64,
    pub top: f64,
    pub scale: Vec2,
    pub size: f64,
}

impl Placement {
    /// A placement; `None` unless every number is finite, the scale is neither 0 nor extreme and
    /// the size is within [`SIZE_RANGE`].
    pub(crate) fn new(left: f64, top: f64, scale: Vec2, size: f64) -> Option<Self> {
        let factor = |f: f64| f.is_finite() && (FACTOR_RANGE.0..=FACTOR_RANGE.1).contains(&f.abs());
        let sane = left.is_finite()
            && top.is_finite()
            && left.abs() < 1.0e9
            && top.abs() < 1.0e9
            && factor(scale.x)
            && factor(scale.y)
            && (SIZE_RANGE.0..=SIZE_RANGE.1).contains(&size);
        sane.then_some(Self {
            left,
            top,
            scale,
            size,
        })
    }

    /// The padding of a text with a background, in text space: (x, y).
    fn padding(&self, background: Option<f64>) -> (f64, f64) {
        match background {
            Some(_) => (0.25 * self.size, 0.125 * self.size),
            None => (0.0, 0.0),
        }
    }

    /// The text's box in layout space, normalised: the layout's `width` x `height` in text space,
    /// padded when there is a background with `roundness`, and scaled. A background is at least
    /// as wide as its rounded ends need.
    pub(crate) fn bounds(&self, width: f64, height: f64, background: Option<f64>) -> Rect {
        let (pad_x, pad_y) = self.padding(background);
        let width = match background {
            Some(roundness) => width.max((height + 2.0 * pad_y) * roundness - 2.0 * pad_x),
            None => width,
        };
        Rect::new(
            self.left - pad_x * self.scale.x,
            self.top - pad_y * self.scale.y,
            self.left + (width + pad_x) * self.scale.x,
            self.top + (height + pad_y) * self.scale.y,
        )
        .abs()
    }

    /// The corner radius of the background's box.
    pub(crate) fn corner_radius(bounds: Rect, roundness: f64) -> f64 {
        bounds.height() / 2.0 * roundness
    }

    /// A point of layout space in text space.
    pub(crate) fn to_text(self, point: Point) -> Point {
        Point::new(
            (point.x - self.left) / self.scale.x,
            (point.y - self.top) / self.scale.y,
        )
    }

    /// A point of text space in layout space.
    pub(crate) fn to_layout(self, x: f64, y: f64) -> Point {
        Point::new(self.left + x * self.scale.x, self.top + y * self.scale.y)
    }
}

/// The background chosen for a text colour, black or white.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Backdrop {
    /// sRGB, 0 to 1.
    pub color: [f32; 3],
    /// A light background makes dark text thin, so it is emboldened.
    pub light: bool,
}

const DARK: f32 = 20.0 / 255.0;
const LIGHT: f32 = 235.0 / 255.0;
/// How much a text on a light background is emboldened, in text-space pixels.
pub(crate) const LIGHT_BACKGROUND_EMBOLDENING: f32 = 0.2;

fn luminance(srgb: [f32; 3]) -> f32 {
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(srgb[0]) + 0.7152 * linear(srgb[1]) + 0.0722 * linear(srgb[2])
}

fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Black or white, whichever contrasts more with `text` (WCAG luminance ratio on linearised
/// sRGB); black on a tie.
pub(crate) fn backdrop(text: [f32; 3]) -> Backdrop {
    let text = luminance(text.map(|c| {
        if c.is_finite() {
            c.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }));
    let (dark, light) = (luminance([DARK; 3]), luminance([LIGHT; 3]));
    if contrast(text, light) > contrast(text, dark) {
        Backdrop {
            color: [LIGHT; 3],
            light: true,
        }
    } else {
        Backdrop {
            color: [DARK; 3],
            light: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(scale: Vec2) -> Placement {
        Placement::new(100.0, 50.0, scale, 16.0).unwrap()
    }

    #[test]
    fn a_text_without_background_is_its_layout_scaled() {
        let bounds = place(Vec2::new(2.0, 0.5)).bounds(40.0, 20.0, None);
        assert_eq!(bounds, Rect::new(100.0, 50.0, 180.0, 60.0));
    }

    #[test]
    fn a_background_pads_in_text_space_and_scales_the_padding() {
        // padding 4 and 2 at size 16
        let bounds = place(Vec2::new(2.0, 1.0)).bounds(40.0, 20.0, Some(0.1));
        assert_eq!(bounds, Rect::new(92.0, 48.0, 188.0, 72.0));
    }

    #[test]
    fn a_background_is_wide_enough_for_its_ends() {
        // (height + 2 * pad_y) * roundness - 2 * pad_x = (20 + 4) * 1 - 8 = 16, wider than 5
        let bounds = place(Vec2::new(1.0, 1.0)).bounds(5.0, 20.0, Some(1.0));
        assert_eq!(bounds.width(), 4.0 + 16.0 + 4.0);
        let wide = place(Vec2::new(1.0, 1.0)).bounds(50.0, 20.0, Some(1.0));
        assert_eq!(wide.width(), 58.0);
    }

    #[test]
    fn a_negative_scale_mirrors_and_the_box_stays_normalised() {
        let bounds = place(Vec2::new(-1.0, -2.0)).bounds(40.0, 20.0, None);
        assert_eq!(bounds, Rect::new(60.0, 10.0, 100.0, 50.0));
        assert!(bounds.width() > 0.0 && bounds.height() > 0.0);
    }

    #[test]
    fn the_pill_corner_is_half_the_box_height_times_roundness() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 24.0);
        assert_eq!(Placement::corner_radius(bounds, 1.0), 12.0);
        assert_eq!(Placement::corner_radius(bounds, 0.5), 6.0);
        assert_eq!(Placement::corner_radius(bounds, 0.0), 0.0);
    }

    #[test]
    fn a_placement_refuses_what_is_not_a_text() {
        let one = Vec2::new(1.0, 1.0);
        assert!(Placement::new(f64::NAN, 0.0, one, 16.0).is_none());
        assert!(Placement::new(0.0, 0.0, Vec2::new(0.0, 1.0), 16.0).is_none());
        assert!(Placement::new(0.0, 0.0, Vec2::new(1.0e9, 1.0), 16.0).is_none());
        assert!(Placement::new(0.0, 0.0, one, 0.0).is_none());
        assert!(Placement::new(0.0, 0.0, one, 1.0e9).is_none());
        assert!(Placement::new(0.0, 0.0, one, f64::INFINITY).is_none());
        assert!(Placement::new(0.0, 0.0, Vec2::new(-2.0, 3.0), 16.0).is_some());
    }

    #[test]
    fn the_background_contrasts_with_the_text() {
        let black = backdrop([0.0; 3]);
        assert!(black.light && black.color == [LIGHT; 3]);
        assert!(!backdrop([1.0; 3]).light);
        assert!(!backdrop([1.0, 0.9, 0.0]).light, "yellow is light");
        assert!(backdrop([0.1, 0.1, 0.5]).light, "dark blue");
        // mid grey is nearer white in luminance terms: sRGB 0.5 has luminance 0.21
        assert!(!backdrop([0.5; 3]).light);
        assert!(backdrop([f32::NAN; 3]).light, "not a number is black");
    }

    #[test]
    fn a_point_goes_to_text_space_and_back() {
        let place = place(Vec2::new(2.0, -4.0));
        let point = place.to_layout(3.0, 5.0);
        assert_eq!(point, Point::new(106.0, 30.0));
        assert_eq!(place.to_text(point), Point::new(3.0, 5.0));
    }
}
