//! Fonts and layouts: the system's fonts by a CSS family list, a layout per (content, size),
//! and the caret and selection rectangles of a layout.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use kurbo::Rect;
use parley::fontique::{FontStyle, FontWeight};
use parley::setting::{FontFeature, Tag};
use parley::style::{FontFamily, FontFeatures, LineHeight, StyleProperty};
use parley::{Affinity, Cursor, FontContext, Layout, LayoutContext, Selection};

use super::{LINE_HEIGHT, MAX_CHARS, Placement, SIZE_RANGE};

/// The most layouts kept at once; a text layout is dropped once unused, this bounds one pass.
const MAX_LAYOUTS: usize = 1024;
/// The caret's width in layout space.
pub(crate) const CARET_WIDTH: f64 = 2.0;
const OBLIQUE_ANGLE: f32 = 14.0;

/// The slant of the font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Slant {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// The font a text uses.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FontSpec {
    /// A CSS `font-family` list.
    pub families: String,
    /// 1 to 1000.
    pub weight: f32,
    pub slant: Slant,
    /// OpenType features as (tag, value); a tag that isn't four printable ASCII characters is
    /// left out.
    pub features: Vec<(String, u16)>,
}

impl Default for FontSpec {
    fn default() -> Self {
        Self {
            families: "sans-serif".to_owned(),
            weight: 400.0,
            slant: Slant::Normal,
            features: Vec::new(),
        }
    }
}

impl FontSpec {
    fn weight(&self) -> FontWeight {
        let weight = if self.weight.is_finite() {
            self.weight
        } else {
            400.0
        };
        FontWeight::new(weight.clamp(1.0, 1000.0))
    }

    fn families(&self) -> &str {
        if self.families.trim().is_empty() {
            "sans-serif"
        } else {
            &self.families
        }
    }

    fn features(&self) -> Vec<FontFeature> {
        self.features
            .iter()
            .filter_map(|(tag, value)| Some(FontFeature::new(Tag::parse(tag)?, *value)))
            .collect()
    }
}

/// A laid-out text: one line per `\n`, no wrapping, line height 1.25 times the size.
pub(crate) struct TextLayout {
    pub(crate) layout: Layout<()>,
    text: String,
}

impl std::fmt::Debug for TextLayout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextLayout")
            .field("text", &self.text)
            .finish_non_exhaustive()
    }
}

impl TextLayout {
    /// The text as laid out: bounded and without control characters.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The widest line, trailing spaces included; an empty text has none.
    pub(crate) fn width(&self) -> f64 {
        if self.text.is_empty() {
            return 0.0;
        }
        f64::from(self.layout.full_width())
    }

    pub(crate) fn height(&self) -> f64 {
        f64::from(self.layout.height())
    }

    /// A collapsed selection at a byte index of the text, which is on a character boundary.
    pub(crate) fn selection_at(&self, index: usize) -> Selection {
        Selection::from_byte_index(
            &self.layout,
            index.min(self.text.len()),
            Affinity::Downstream,
        )
    }

    /// The caret of `cursor` in layout space: [`CARET_WIDTH`] wide, as high as the scaled font
    /// size less 2 (at least 1), centred in the line.
    pub(crate) fn caret(&self, cursor: &Cursor, place: &Placement) -> Rect {
        let line = cursor.geometry(&self.layout, 0.0);
        let centre = place.to_layout(
            f64::midpoint(line.x0, line.x1),
            f64::midpoint(line.y0, line.y1),
        );
        let height = (place.size * place.scale.y.abs() - 2.0).max(1.0);
        Rect::from_center_size(centre, (CARET_WIDTH, height))
    }

    /// One rectangle per line the selection covers, in layout space.
    pub(crate) fn highlight(&self, selection: &Selection, place: &Placement) -> Vec<Rect> {
        selection
            .geometry(&self.layout)
            .into_iter()
            .map(|(bounds, _)| {
                let a = place.to_layout(bounds.x0, bounds.y0);
                let b = place.to_layout(bounds.x1, bounds.y1);
                Rect::from_points(a, b)
            })
            .collect()
    }
}

struct Cached {
    layout: Arc<TextLayout>,
    used: bool,
}

/// The system's fonts and the layouts made from them.
///
/// A layout is cached by its text and size; [`Fonts::sweep`] drops those not asked for since
/// the last sweep.
pub(crate) struct Fonts {
    /// Built by the first layout: scanning the system's fonts costs time and memory.
    system: Option<FontContext>,
    layouts: LayoutContext<()>,
    spec: FontSpec,
    cache: HashMap<(u64, u32), Cached>,
}

impl std::fmt::Debug for Fonts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fonts")
            .field("spec", &self.spec)
            .field("layouts", &self.cache.len())
            .finish_non_exhaustive()
    }
}

fn hash(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A font size a layout is made at: a number that isn't one is the smallest.
pub(crate) fn clamp_size(size: f64) -> f64 {
    if size.is_finite() {
        size.clamp(SIZE_RANGE.0, SIZE_RANGE.1)
    } else {
        SIZE_RANGE.0
    }
}

#[expect(clippy::cast_possible_truncation, reason = "bounded to the size range")]
fn clamped(size: f64) -> f32 {
    clamp_size(size) as f32
}

impl Fonts {
    /// `spec` is the font every text uses.
    pub(crate) fn new(spec: FontSpec) -> Self {
        Self {
            system: None,
            layouts: LayoutContext::new(),
            spec,
            cache: HashMap::new(),
        }
    }

    /// The layout of `content` at `size`: the cached one when the same text was laid out at that
    /// size. The content is cut to [`MAX_CHARS`] and loses its control characters except
    /// newlines and tabs.
    pub(crate) fn layout(&mut self, content: &str, size: f64) -> Arc<TextLayout> {
        let size = clamped(size);
        let content = atria_core::bounded(content, MAX_CHARS);
        let key = (hash(&content), size.to_bits());
        if let Some(cached) = self.cache.get_mut(&key)
            && cached.layout.text == content
        {
            cached.used = true;
            return Arc::clone(&cached.layout);
        }
        let layout = Arc::new(self.build(&content, size));
        if self.cache.len() >= MAX_LAYOUTS {
            self.sweep();
        }
        if self.cache.len() < MAX_LAYOUTS {
            self.cache.insert(
                key,
                Cached {
                    layout: Arc::clone(&layout),
                    used: true,
                },
            );
        }
        layout
    }

    /// Takes a new font for the texts laid out from now on; the cache is dropped.
    pub(crate) fn set_spec(&mut self, spec: FontSpec) {
        if spec != self.spec {
            self.spec = spec;
            self.cache.clear();
        }
    }

    /// Drops the layouts not asked for since the last sweep.
    pub(crate) fn sweep(&mut self) {
        self.cache
            .retain(|_, cached| std::mem::take(&mut cached.used));
    }

    #[cfg(test)]
    pub(crate) fn has_system(&self) -> bool {
        self.system.is_some()
    }

    /// How many layouts are cached.
    #[cfg(test)]
    pub(crate) fn cached(&self) -> usize {
        self.cache.len()
    }

    fn build(&mut self, content: &str, size: f32) -> TextLayout {
        let text = atria_core::bounded(content, MAX_CHARS);
        let system = self.system.get_or_insert_with(FontContext::new);
        let mut builder = self.layouts.ranged_builder(system, &text, 1.0, false);
        builder.push_default(StyleProperty::FontFamily(FontFamily::Source(Cow::Owned(
            self.spec.families().to_owned(),
        ))));
        builder.push_default(StyleProperty::FontSize(size));
        builder.push_default(StyleProperty::FontWeight(self.spec.weight()));
        builder.push_default(StyleProperty::FontStyle(match self.spec.slant {
            Slant::Normal => FontStyle::Normal,
            Slant::Italic => FontStyle::Italic,
            Slant::Oblique => FontStyle::Oblique(Some(OBLIQUE_ANGLE)),
        }));
        builder.push_default(StyleProperty::FontFeatures(FontFeatures::List(Cow::Owned(
            self.spec.features(),
        ))));
        #[expect(clippy::cast_possible_truncation, reason = "1.25 is exact in f32")]
        builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            LINE_HEIGHT as f32,
        )));
        let mut layout = builder.build(&text);
        layout.break_all_lines(None);
        TextLayout { layout, text }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn fonts() -> Fonts {
        Fonts::new(FontSpec::default())
    }

    #[test]
    fn the_system_fonts_load_with_the_first_layout() {
        let mut fonts = fonts();
        assert!(!fonts.has_system());
        fonts.layout("a", 16.0);
        assert!(fonts.has_system());
    }

    #[test]
    fn a_layout_is_shared_while_its_content_stays() {
        let mut fonts = fonts();
        let first = fonts.layout("hello", 16.0);
        assert!(Arc::ptr_eq(&first, &fonts.layout("hello", 16.0)));
        let other = fonts.layout("hello!", 16.0);
        assert!(!Arc::ptr_eq(&first, &other));
        assert!(!Arc::ptr_eq(&other, &fonts.layout("hello", 18.0)));
        assert_eq!(fonts.cached(), 3, "one layout per text and size");
    }

    #[test]
    fn a_sweep_drops_the_layouts_nobody_asked_for() {
        let mut fonts = fonts();
        fonts.layout("a", 16.0);
        fonts.layout("b", 16.0);
        fonts.sweep();
        assert_eq!(fonts.cached(), 2, "asked for since the start");
        fonts.layout("b", 16.0);
        fonts.sweep();
        assert_eq!(fonts.cached(), 1);
        fonts.sweep();
        assert_eq!(fonts.cached(), 0);
    }

    #[test]
    fn the_cache_is_bounded() {
        let mut fonts = fonts();
        for id in 0..(MAX_LAYOUTS as u64 * 2) {
            fonts.layout(&id.to_string(), 12.0);
        }
        assert!(fonts.cached() <= MAX_LAYOUTS);
    }

    #[test]
    fn lines_are_one_and_a_quarter_times_the_size_and_do_not_wrap() {
        let mut fonts = fonts();
        let one = fonts.layout("ab", 20.0);
        assert!((one.height() - 25.0).abs() < 0.01, "{}", one.height());
        let two = fonts.layout("ab\ncd", 20.0);
        assert!((two.height() - 50.0).abs() < 0.01);
        let long = fonts.layout(&"w".repeat(2000), 20.0);
        assert!((long.height() - 25.0).abs() < 0.01, "one line, no wrapping");
    }

    #[test]
    fn an_empty_text_has_a_line() {
        let layout = fonts().layout("", 20.0);
        assert!((layout.height() - 25.0).abs() < 0.01, "{}", layout.height());
        assert_eq!(layout.width(), 0.0);
    }

    #[test]
    fn hostile_content_and_sizes_are_bounded() {
        let mut fonts = fonts();
        let huge = "a".repeat(MAX_CHARS * 3);
        assert_eq!(fonts.layout(&huge, 16.0).text().chars().count(), MAX_CHARS);
        assert_eq!(fonts.layout("a\u{0}\r\u{202e}b", 16.0).text(), "ab");
        for size in [f64::NAN, f64::INFINITY, -5.0, 0.0, 1.0e30] {
            let layout = fonts.layout("ab", size);
            assert!(layout.height().is_finite() && layout.height() <= SIZE_RANGE.1 * 1.25 + 1.0);
        }
    }

    #[test]
    fn a_bad_font_spec_falls_back() {
        let mut fonts = Fonts::new(FontSpec {
            families: "  ".to_owned(),
            weight: f32::NAN,
            slant: Slant::Oblique,
            features: vec![("zero".to_owned(), 1), ("not a tag".to_owned(), 1)],
        });
        assert!(fonts.layout("0", 16.0).width() > 0.0);
    }

    #[test]
    fn a_layout_crosses_threads() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<TextLayout>();
    }

    #[test]
    fn the_caret_is_centred_in_the_line_and_the_highlight_has_a_rectangle_per_line() {
        let mut fonts = fonts();
        let layout = fonts.layout("ab\ncd", 20.0);
        let place = Placement::new(10.0, 100.0, kurbo::Vec2::new(1.0, 1.0), 20.0).unwrap();
        let caret = layout.caret(&layout.selection_at(0).focus(), &place);
        assert_eq!(caret.width(), CARET_WIDTH);
        assert!((caret.height() - 18.0).abs() < 1.0e-9);
        assert!(
            (caret.center().y - (100.0 + 12.5)).abs() < 0.01,
            "{caret:?}"
        );
        let second = layout.caret(&layout.selection_at(3).focus(), &place);
        assert!((second.center().y - (100.0 + 37.5)).abs() < 0.01);

        let all = Selection::new(
            layout.selection_at(0).focus(),
            layout.selection_at(5).focus(),
        );
        let rects = layout.highlight(&all, &place);
        assert_eq!(rects.len(), 2);
        assert!(rects[1].y0 > rects[0].y0);
        let tall = Placement::new(10.0, 100.0, kurbo::Vec2::new(1.0, 1.0), 1.0).unwrap();
        assert_eq!(
            layout
                .caret(&layout.selection_at(0).focus(), &tall)
                .height(),
            1.0
        );
    }
}
