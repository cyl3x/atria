//! Drawing a text into a tile: its background, outline glyphs as paths and colour bitmap glyphs
//! as images.

use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;

use kurbo::{PathEl, Rect, RoundedRect, Shape};
use parley::{GlyphRun, PositionedLayoutItem};
use skrifa::bitmap::{BitmapData, BitmapGlyph, Origin};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::types::F2Dot14;
use skrifa::{FontRef, GlyphId, MetadataProvider};
use tiny_skia::{
    Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Stroke,
    Transform,
};

use super::layout::TextLayout;
use super::{LIGHT_BACKGROUND_EMBOLDENING, Placement, backdrop};

/// The widest or highest colour bitmap glyph taken, in pixels.
const MAX_BITMAP_SIDE: u32 = 1024;
/// The bytes a bitmap glyph's decoder may allocate.
const MAX_BITMAP_BYTES: u64 = 8 << 20;
/// The decoded bitmap glyphs kept while one text is drawn.
const MAX_BITMAPS_KEPT: usize = 256;
/// The synthetic emboldening of a font that asks for it, as a part of the font size.
const SYNTHETIC_EMBOLDENING: f32 = 1.0 / 48.0;

/// A text to draw: its layout, where it is, its colour and, with a background, the roundness of
/// the pill behind it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Painted<'a> {
    pub layout: &'a TextLayout,
    pub place: Placement,
    /// Straight sRGB and alpha, 0 to 1.
    pub color: [f32; 4],
    pub background: Option<f64>,
}

/// Draws the text into `pixmap`; `to_pixels` maps layout space to the pixmap's pixels, so a tile
/// passes its own offset and scale.
///
/// A text off the pixmap draws nothing and allocates nothing; one that touches it costs one
/// layer the size of the part that does.
pub(crate) fn draw(pixmap: &mut PixmapMut<'_>, to_pixels: Transform, text: &Painted<'_>) {
    let bounds = text
        .place
        .bounds(text.layout.width(), text.layout.height(), text.background);
    let reach = Rect::new(
        0.0,
        0.0,
        f64::from(pixmap.width()),
        f64::from(pixmap.height()),
    );
    // outlines hang over the box by about a size, and an italic leans out of it
    let margin = text.place.size * text.place.scale.x.abs().max(text.place.scale.y.abs());
    let Some(area) = pixels_of(bounds.inflate(margin, margin), to_pixels, reach) else {
        return;
    };
    let (x, y, width, height) = area;
    let Some(mut layer) = Pixmap::new(width, height) else {
        return;
    };
    #[expect(clippy::cast_precision_loss, reason = "a pixel offset within a tile")]
    let to_layer = Transform::from_translate(-(x as f32), -(y as f32)).pre_concat(to_pixels);

    let color = text.color.map(|c| {
        if c.is_finite() {
            c.clamp(0.0, 1.0)
        } else {
            0.0
        }
    });
    let rgb = [color[0], color[1], color[2]];
    let mut embolden = 0.0;
    if let Some(roundness) = text.background {
        let shade = backdrop(rgb);
        if shade.light {
            embolden = LIGHT_BACKGROUND_EMBOLDENING;
        }
        fill_pill(&mut layer, to_layer, bounds, roundness, shade.color);
    }
    draw_glyphs(
        &mut layer,
        to_layer,
        text,
        Color::from_rgba(rgb[0], rgb[1], rgb[2], 1.0).unwrap_or(Color::BLACK),
        embolden,
    );

    let paint = PixmapPaint {
        opacity: color[3],
        ..PixmapPaint::default()
    };
    // the layer is a whole: overlaps inside it don't add up the opacity
    #[expect(clippy::cast_possible_wrap, reason = "inside the pixmap")]
    pixmap.draw_pixmap(
        x as i32,
        y as i32,
        layer.as_ref(),
        &paint,
        Transform::identity(),
        None,
    );
}

/// The pixels of `rect` (layout space) that fall inside `reach`: (x, y, width, height); `None`
/// when none do or `rect` isn't finite.
fn pixels_of(rect: Rect, to_pixels: Transform, reach: Rect) -> Option<(u32, u32, u32, u32)> {
    if !rect.is_finite() {
        return None;
    }
    #[expect(clippy::cast_possible_truncation, reason = "tiny-skia is f32")]
    let mut corners = [
        tiny_skia::Point::from_xy(rect.x0 as f32, rect.y0 as f32),
        tiny_skia::Point::from_xy(rect.x1 as f32, rect.y0 as f32),
        tiny_skia::Point::from_xy(rect.x0 as f32, rect.y1 as f32),
        tiny_skia::Point::from_xy(rect.x1 as f32, rect.y1 as f32),
    ];
    to_pixels.map_points(&mut corners);
    let (mut left, mut top, mut right, mut bottom) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for corner in corners {
        left = left.min(f64::from(corner.x));
        right = right.max(f64::from(corner.x));
        top = top.min(f64::from(corner.y));
        bottom = bottom.max(f64::from(corner.y));
    }
    let seen = Rect::new(left, top, right, bottom).intersect(reach);
    if !seen.is_finite() || seen.width() <= 0.0 || seen.height() <= 0.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "inside the pixmap"
    )]
    {
        let (x, y) = (seen.x0.floor() as u32, seen.y0.floor() as u32);
        let width = (seen.x1.ceil() as u32).saturating_sub(x).max(1);
        let height = (seen.y1.ceil() as u32).saturating_sub(y).max(1);
        Some((x, y, width, height))
    }
}

fn fill_pill(
    layer: &mut Pixmap,
    to_layer: Transform,
    bounds: Rect,
    roundness: f64,
    shade: [f32; 3],
) {
    let radius = Placement::corner_radius(bounds, roundness.clamp(0.0, 1.0))
        .min(bounds.width().min(bounds.height()) / 2.0)
        .max(0.0);
    let mut builder = PathBuilder::new();
    #[expect(clippy::cast_possible_truncation, reason = "tiny-skia is f32")]
    let point = |p: kurbo::Point| (p.x as f32, p.y as f32);
    for element in RoundedRect::from_rect(bounds, radius).path_elements(0.05) {
        match element {
            PathEl::MoveTo(p) => builder.move_to(point(p).0, point(p).1),
            PathEl::LineTo(p) => builder.line_to(point(p).0, point(p).1),
            PathEl::QuadTo(c, p) => builder.quad_to(point(c).0, point(c).1, point(p).0, point(p).1),
            PathEl::CurveTo(a, b, p) => {
                builder.cubic_to(
                    point(a).0,
                    point(a).1,
                    point(b).0,
                    point(b).1,
                    point(p).0,
                    point(p).1,
                );
            }
            PathEl::ClosePath => builder.close(),
        }
    }
    let Some(path) = builder.finish() else { return };
    let mut shading = Paint::default();
    shading.set_color(Color::from_rgba(shade[0], shade[1], shade[2], 1.0).unwrap_or(Color::BLACK));
    shading.anti_alias = true;
    layer.fill_path(&path, &shading, FillRule::Winding, to_layer, None);
}

/// A glyph outline into text space: y flips, and `skew` leans it.
struct Pen<'a> {
    builder: &'a mut PathBuilder,
    x: f32,
    y: f32,
    skew: f32,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x + self.skew * y, self.y - y)
    }
}

impl OutlinePen for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.builder.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.at(x, y);
        self.builder.line_to(x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (c, p) = (self.at(cx0, cy0), self.at(x, y));
        self.builder.quad_to(c.0, c.1, p.0, p.1);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (first, second, end) = (self.at(cx0, cy0), self.at(cx1, cy1), self.at(x, y));
        self.builder
            .cubic_to(first.0, first.1, second.0, second.1, end.0, end.1);
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

type BitmapKey = (u64, u32, u32, u32);

/// What drawing the runs of one text shares.
struct Ink {
    /// Text space to the layer's pixels.
    to_text: Transform,
    reach: Rect,
    size: f32,
    paint: Paint<'static>,
    embolden: f32,
    bitmaps: HashMap<BitmapKey, Option<Rc<Pixmap>>>,
}

fn draw_glyphs(
    layer: &mut Pixmap,
    to_layer: Transform,
    text: &Painted<'_>,
    color: Color,
    embolden: f32,
) {
    let place = &text.place;
    #[expect(clippy::cast_possible_truncation, reason = "tiny-skia is f32")]
    let to_text = to_layer.pre_concat(Transform::from_row(
        place.scale.x as f32,
        0.0,
        0.0,
        place.scale.y as f32,
        place.left as f32,
        place.top as f32,
    ));
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    #[expect(clippy::cast_possible_truncation, reason = "tiny-skia is f32")]
    let mut ink = Ink {
        to_text,
        reach: Rect::new(
            0.0,
            0.0,
            f64::from(layer.width()),
            f64::from(layer.height()),
        ),
        size: place.size as f32,
        paint,
        embolden,
        bitmaps: HashMap::new(),
    };
    let device_scale = f64::from(to_layer.sy.abs().max(to_layer.kx.abs())) * place.scale.y.abs();
    for line in text.layout.layout.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(run) = item {
                ink.run(layer, &run, device_scale);
            }
        }
    }
}

impl Ink {
    /// The glyphs of one run: their outlines as one path, and each colour bitmap on its own.
    fn run(&mut self, layer: &mut Pixmap, run: &GlyphRun<'_, ()>, device_scale: f64) {
        let parley_run = run.run();
        let font = parley_run.font();
        let Ok(font_ref) = FontRef::from_index(font.data.data(), font.index) else {
            return;
        };
        let coords: Vec<F2Dot14> = parley_run
            .normalized_coords()
            .iter()
            .map(|c| F2Dot14::from_bits(c.to_bits()))
            .collect();
        let location = LocationRef::new(&coords);
        let font_size = parley_run.font_size();
        let synthesis = parley_run.synthesis();
        let skew = synthesis
            .skew()
            .map_or(0.0, |degrees| degrees.to_radians().tan());
        let weight = self.embolden
            + if synthesis.embolden() {
                font_size * SYNTHETIC_EMBOLDENING
            } else {
                0.0
            };
        let outlines = font_ref.outline_glyphs();
        let strikes = font_ref.bitmap_strikes();
        #[expect(clippy::cast_possible_truncation, reason = "a device size")]
        let ppem = ((f64::from(font_size) * device_scale) as f32).max(1.0);

        let mut builder = PathBuilder::new();
        for glyph in run.positioned_glyphs() {
            let within = Rect::new(
                f64::from(glyph.x - self.size),
                f64::from(glyph.y - 1.5 * self.size),
                f64::from(glyph.x + glyph.advance + self.size),
                f64::from(glyph.y + 0.6 * self.size),
            );
            if pixels_of(within, self.to_text, self.reach).is_none() {
                continue;
            }
            let id = GlyphId::new(glyph.id);
            if let Some(bitmap) = strikes.glyph_for_size(Size::new(ppem), id) {
                let key = (font.data.id(), font.index, glyph.id, ppem.to_bits());
                if self.bitmap(layer, key, &bitmap, (glyph.x, glyph.y), font_size) {
                    continue;
                }
            }
            if let Some(outline) = outlines.get(id) {
                let mut pen = Pen {
                    builder: &mut builder,
                    x: glyph.x,
                    y: glyph.y,
                    skew,
                };
                // a glyph that fails to draw leaves a gap, as a missing one does
                let _drawn = outline.draw(
                    DrawSettings::unhinted(Size::new(font_size), location),
                    &mut pen,
                );
            }
        }
        if let Some(path) = builder.finish() {
            layer.fill_path(&path, &self.paint, FillRule::Winding, self.to_text, None);
            if weight > 0.0 {
                let stroke = Stroke {
                    width: weight,
                    ..Stroke::default()
                };
                layer.stroke_path(&path, &self.paint, &stroke, self.to_text, None);
            }
        }
    }

    /// Draws a colour bitmap glyph at the glyph's origin; `false` when it has none to draw, a
    /// mask or data that doesn't decode.
    fn bitmap(
        &mut self,
        layer: &mut Pixmap,
        key: BitmapKey,
        bitmap: &BitmapGlyph<'_>,
        origin: (f32, f32),
        font_size: f32,
    ) -> bool {
        if self.bitmaps.len() >= MAX_BITMAPS_KEPT {
            self.bitmaps.clear();
        }
        let image = self.bitmaps.entry(key).or_insert_with(|| {
            bitmap_pixmap(&bitmap.data, bitmap.width, bitmap.height).map(Rc::new)
        });
        let Some(image) = image else {
            return false;
        };
        let scale = font_size / bitmap.ppem_y.max(1.0);
        let top = match bitmap.placement_origin {
            Origin::TopLeft => origin.1 - bitmap.inner_bearing_y * scale,
            Origin::BottomLeft => {
                let height = f32::from(u16::try_from(bitmap.height).unwrap_or(u16::MAX));
                origin.1 - (bitmap.inner_bearing_y + height) * scale
            }
        };
        let placed = self
            .to_text
            .pre_translate(origin.0 + bitmap.inner_bearing_x * scale, top)
            .pre_scale(scale, scale);
        let paint = PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        layer.draw_pixmap(0, 0, Pixmap::as_ref(image), &paint, placed, None);
        true
    }
}

/// A colour bitmap glyph as a premultiplied pixmap; `None` for a mask or data that doesn't
/// decode within the limits.
fn bitmap_pixmap(data: &BitmapData<'_>, width: u32, height: u32) -> Option<Pixmap> {
    if width == 0 || height == 0 || width > MAX_BITMAP_SIDE || height > MAX_BITMAP_SIDE {
        return None;
    }
    match data {
        BitmapData::Png(bytes) => decode_png(bytes),
        BitmapData::Bgra(bytes) => {
            let expected = usize::try_from(u64::from(width) * u64::from(height) * 4).ok()?;
            let mut rgba = bytes.get(..expected)?.to_vec();
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(width, height)?)
        }
        BitmapData::Mask(_) => None,
    }
}

/// A PNG as a premultiplied pixmap, within [`MAX_BITMAP_SIDE`] and [`MAX_BITMAP_BYTES`].
fn decode_png(bytes: &[u8]) -> Option<Pixmap> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_BITMAP_SIDE);
    limits.max_image_height = Some(MAX_BITMAP_SIDE);
    limits.max_alloc = Some(MAX_BITMAP_BYTES);
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    reader.limits(limits);
    let decoded = reader.decode().ok()?.into_rgba8();
    let (width, height) = decoded.dimensions();
    let mut rgba = decoded.into_raw();
    for [red, green, blue, alpha] in rgba.as_chunks_mut::<4>().0 {
        let alpha = u16::from(*alpha);
        for channel in [red, green, blue] {
            *channel = u8::try_from((u16::from(*channel) * alpha + 127) / 255).unwrap_or(u8::MAX);
        }
    }
    Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(width, height)?)
}

#[cfg(test)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "pixel arithmetic on small test images"
)]
mod tests {
    use kurbo::Vec2;

    use super::super::layout::{FontSpec, Fonts};
    use super::*;

    fn painted(
        layout: &TextLayout,
        left: f64,
        scale: Vec2,
        color: [f32; 4],
        background: Option<f64>,
    ) -> Painted<'_> {
        Painted {
            layout,
            place: Placement::new(left, 4.0, scale, 20.0).unwrap(),
            color,
            background,
        }
    }

    fn opaque(pixmap: &Pixmap) -> usize {
        pixmap.pixels().iter().filter(|p| p.alpha() > 0).count()
    }

    fn at(pixmap: &Pixmap, x: u32, y: u32) -> tiny_skia::PremultipliedColorU8 {
        pixmap.pixel(x, y).unwrap()
    }

    #[test]
    fn a_glyph_lands_in_its_tile_and_only_there() {
        let mut fonts = Fonts::new(FontSpec::default());
        let layout = fonts.layout("I", 20.0);
        let text = painted(
            &layout,
            120.0 + 10.0,
            Vec2::new(1.0, 1.0),
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        let (mut left, mut right) = (Pixmap::new(120, 60).unwrap(), Pixmap::new(120, 60).unwrap());
        draw(&mut left.as_mut(), Transform::identity(), &text);
        draw(
            &mut right.as_mut(),
            Transform::from_translate(-120.0, 0.0),
            &text,
        );
        assert_eq!(opaque(&left), 0, "nothing in the tile left of the text");
        assert!(opaque(&right) > 10, "the glyph is in the right tile");
        assert!(right.pixels().iter().any(|p| p.alpha() == 255));
    }

    #[test]
    fn a_tile_scale_makes_more_pixels() {
        let mut fonts = Fonts::new(FontSpec::default());
        let layout = fonts.layout("I", 20.0);
        let text = painted(
            &layout,
            10.0,
            Vec2::new(1.0, 1.0),
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        let (mut one, mut two) = (
            Pixmap::new(100, 60).unwrap(),
            Pixmap::new(200, 120).unwrap(),
        );
        draw(&mut one.as_mut(), Transform::identity(), &text);
        draw(&mut two.as_mut(), Transform::from_scale(2.0, 2.0), &text);
        assert!(opaque(&two) > opaque(&one) * 2);
    }

    #[test]
    fn a_text_off_the_tile_draws_nothing() {
        let mut fonts = Fonts::new(FontSpec::default());
        let layout = fonts.layout(&"W".repeat(MAX_CHARS_FOR_TEST), 20.0);
        let mut tile = Pixmap::new(64, 64).unwrap();
        let far = painted(
            &layout,
            1.0e6,
            Vec2::new(1.0, 1.0),
            [0.0, 0.0, 0.0, 1.0],
            Some(1.0),
        );
        draw(&mut tile.as_mut(), Transform::identity(), &far);
        assert_eq!(opaque(&tile), 0);
        let nan = Painted {
            place: Placement {
                left: f64::NAN,
                ..far.place
            },
            ..far
        };
        draw(&mut tile.as_mut(), Transform::identity(), &nan);
        assert_eq!(opaque(&tile), 0);
        let long = painted(
            &layout,
            0.0,
            Vec2::new(1.0, 1.0),
            [0.0, 0.0, 0.0, 1.0],
            None,
        );
        draw(&mut tile.as_mut(), Transform::identity(), &long);
        assert!(opaque(&tile) > 0, "the start of a long text is in the tile");
    }

    const MAX_CHARS_FOR_TEST: usize = 4096;

    #[test]
    fn the_text_has_the_colours_opacity() {
        let mut fonts = Fonts::new(FontSpec::default());
        let layout = fonts.layout("WWWW", 40.0);
        let mut full = Pixmap::new(200, 80).unwrap();
        let mut half = Pixmap::new(200, 80).unwrap();
        draw(
            &mut full.as_mut(),
            Transform::identity(),
            &painted(
                &layout,
                4.0,
                Vec2::new(1.0, 1.0),
                [1.0, 0.0, 0.0, 1.0],
                None,
            ),
        );
        draw(
            &mut half.as_mut(),
            Transform::identity(),
            &painted(
                &layout,
                4.0,
                Vec2::new(1.0, 1.0),
                [1.0, 0.0, 0.0, 0.5],
                None,
            ),
        );
        let strongest = |pixmap: &Pixmap| pixmap.pixels().iter().map(|p| p.alpha()).max().unwrap();
        assert_eq!(strongest(&full), 255);
        assert!(
            (126..=129).contains(&strongest(&half)),
            "{}",
            strongest(&half)
        );
        let red = full.pixels().iter().find(|p| p.alpha() == 255).unwrap();
        assert_eq!((red.red(), red.green(), red.blue()), (255, 0, 0));
    }

    #[test]
    fn a_background_is_the_contrasting_pill_with_the_texts_alpha() {
        let mut fonts = Fonts::new(FontSpec::default());
        let layout = fonts.layout("ab", 20.0);
        let text = painted(
            &layout,
            10.0,
            Vec2::new(1.0, 1.0),
            [0.0, 0.0, 0.0, 0.8],
            Some(0.0),
        );
        let mut tile = Pixmap::new(120, 60).unwrap();
        draw(&mut tile.as_mut(), Transform::identity(), &text);
        let bounds = text
            .place
            .bounds(layout.width(), layout.height(), Some(0.0));
        // the box's top-left corner pixel: square corners, nothing but the background
        let corner = at(
            &tile,
            bounds.x0.ceil() as u32 + 1,
            bounds.y0.ceil() as u32 + 1,
        );
        assert!(
            (i32::from(corner.alpha()) - 204).abs() <= 1,
            "{}",
            corner.alpha()
        );
        assert!(
            corner.red() > 150,
            "light background behind black text: {}",
            corner.red()
        );
        assert_eq!(
            at(&tile, bounds.x0 as u32 - 3, bounds.y1 as u32 + 3).alpha(),
            0,
            "outside the box"
        );
        let mut round = Pixmap::new(120, 60).unwrap();
        draw(
            &mut round.as_mut(),
            Transform::identity(),
            &painted(
                &layout,
                10.0,
                Vec2::new(1.0, 1.0),
                [0.0, 0.0, 0.0, 1.0],
                Some(1.0),
            ),
        );
        assert_eq!(
            at(
                &round,
                bounds.x0.ceil() as u32 + 1,
                bounds.y0.ceil() as u32 + 1
            )
            .alpha(),
            0,
            "a rounded corner"
        );
        let dark = painted(
            &layout,
            10.0,
            Vec2::new(1.0, 1.0),
            [1.0, 1.0, 1.0, 1.0],
            Some(0.0),
        );
        let mut tile = Pixmap::new(120, 60).unwrap();
        draw(&mut tile.as_mut(), Transform::identity(), &dark);
        assert!(
            at(
                &tile,
                bounds.x0.ceil() as u32 + 1,
                bounds.y0.ceil() as u32 + 1
            )
            .red()
                < 40
        );
    }

    #[test]
    fn a_negative_scale_mirrors_the_text() {
        let mut fonts = Fonts::new(FontSpec::default());
        let layout = fonts.layout("L", 40.0);
        let mut straight = Pixmap::new(100, 80).unwrap();
        let mut mirrored = Pixmap::new(100, 80).unwrap();
        draw(
            &mut straight.as_mut(),
            Transform::identity(),
            &painted(
                &layout,
                50.0,
                Vec2::new(1.0, 1.0),
                [0.0, 0.0, 0.0, 1.0],
                None,
            ),
        );
        draw(
            &mut mirrored.as_mut(),
            Transform::identity(),
            &painted(
                &layout,
                50.0,
                Vec2::new(-1.0, 1.0),
                [0.0, 0.0, 0.0, 1.0],
                None,
            ),
        );
        let centre = |pixmap: &Pixmap| {
            let (mut sum, mut count) = (0.0, 0.0);
            for (i, p) in pixmap.pixels().iter().enumerate() {
                if p.alpha() > 0 {
                    sum += (i % 100) as f64;
                    count += 1.0;
                }
            }
            sum / count
        };
        assert!(centre(&straight) > 50.0 && centre(&mirrored) < 50.0);
    }

    #[test]
    fn the_pen_flips_y_and_leans_the_outline() {
        let mut builder = PathBuilder::new();
        let mut pen = Pen {
            builder: &mut builder,
            x: 10.0,
            y: 20.0,
            skew: 0.5,
        };
        pen.move_to(0.0, 0.0);
        pen.line_to(0.0, 10.0);
        pen.line_to(4.0, 0.0);
        let bounds = builder.finish().unwrap().bounds();
        assert_eq!(
            (bounds.left(), bounds.right(), bounds.top(), bounds.bottom()),
            (10.0, 15.0, 10.0, 20.0)
        );
    }

    #[test]
    fn glyphs_stand_upright() {
        let mut fonts = Fonts::new(FontSpec::default());
        let layout = fonts.layout("L", 40.0);
        let mut tile = Pixmap::new(100, 80).unwrap();
        draw(
            &mut tile.as_mut(),
            Transform::identity(),
            &painted(
                &layout,
                20.0,
                Vec2::new(1.0, 1.0),
                [0.0, 0.0, 0.0, 1.0],
                None,
            ),
        );
        let row = |y: u32| (0..100).filter(|x| at(&tile, *x, y).alpha() > 128).count();
        let rows: Vec<u32> = (0..80).filter(|y| row(*y) > 0).collect();
        let (top, bottom) = (rows[0], *rows.last().unwrap());
        assert!(
            row(bottom - 1) > row(top + 2) * 2,
            "the foot of the L is at the bottom"
        );
    }

    #[test]
    fn an_italic_leans_and_a_bold_is_heavier() {
        let ink = |spec: FontSpec| {
            let mut fonts = Fonts::new(spec);
            let layout = fonts.layout("lll", 30.0);
            let mut tile = Pixmap::new(120, 60).unwrap();
            draw(
                &mut tile.as_mut(),
                Transform::identity(),
                &painted(
                    &layout,
                    4.0,
                    Vec2::new(1.0, 1.0),
                    [0.0, 0.0, 0.0, 1.0],
                    None,
                ),
            );
            tile.pixels()
                .iter()
                .map(|p| u32::from(p.alpha()))
                .sum::<u32>()
        };
        let regular = ink(FontSpec::default());
        let bold = ink(FontSpec {
            weight: 900.0,
            ..FontSpec::default()
        });
        assert!(bold > regular, "{bold} > {regular}");
        assert!(
            ink(FontSpec {
                slant: super::super::layout::Slant::Italic,
                ..FontSpec::default()
            }) > 0
        );
    }

    fn png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
        image
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn a_png_glyph_decodes_premultiplied_within_limits() {
        let pixmap = decode_png(&png(2, 2, [200, 100, 0, 128])).unwrap();
        let pixel = pixmap.pixel(0, 0).unwrap();
        assert_eq!((pixel.red(), pixel.green(), pixel.alpha()), (100, 50, 128));
        assert!(
            decode_png(&png(MAX_BITMAP_SIDE + 1, 1, [0; 4])).is_none(),
            "too wide"
        );
        assert!(decode_png(b"not a png").is_none());
        assert!(decode_png(&[]).is_none());
        assert!(
            bitmap_pixmap(&BitmapData::Bgra(&[0; 8]), 2, 2).is_none(),
            "short data"
        );
        assert!(bitmap_pixmap(&BitmapData::Bgra(&[255, 0, 0, 255]), 1, 1).is_some());
        assert!(bitmap_pixmap(&BitmapData::Png(&png(1, 1, [0; 4])), 0, 1).is_none());
    }

    #[test]
    fn an_emoji_is_drawn_in_colour_when_the_system_has_a_colour_font() {
        let mut fonts = Fonts::new(FontSpec {
            families: "Noto Color Emoji".to_owned(),
            ..FontSpec::default()
        });
        let layout = fonts.layout("\u{1F600}", 48.0);
        let has_strike = layout.layout.lines().any(|line| {
            line.items().any(|item| match item {
                PositionedLayoutItem::GlyphRun(run) => {
                    let font = run.run().font();
                    FontRef::from_index(font.data.data(), font.index)
                        .is_ok_and(|font| !font.bitmap_strikes().is_empty())
                }
                PositionedLayoutItem::InlineBox(_) => false,
            })
        });
        if !has_strike {
            return;
        }
        let mut tile = Pixmap::new(120, 80).unwrap();
        draw(
            &mut tile.as_mut(),
            Transform::identity(),
            &painted(
                &layout,
                4.0,
                Vec2::new(1.0, 1.0),
                [0.0, 0.0, 0.0, 1.0],
                None,
            ),
        );
        assert!(
            tile.pixels()
                .iter()
                .any(|p| p.alpha() == 255 && (p.red() != p.green() || p.green() != p.blue())),
            "a colour in the picture"
        );
    }
}
