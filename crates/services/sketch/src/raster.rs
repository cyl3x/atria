//! Tiles: plain functions of (the annotations, an output's grid, a scale).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use atria_core::Pixels;
use kurbo::{PathEl, Point, Rect};
use tiny_skia::{Color, FillRule as SkiaRule, Paint, PathBuilder, PixmapMut, Transform};

use crate::document::Element;
use crate::geometry::{self, FillRule, Kind, Outline};
use crate::model::Preview;
use crate::text::raster::Painted;
use crate::text::{self, Text};

/// A tile's side in logical pixels, a multiple of 120 so that it lands on whole device pixels at
/// every fractional scale step.
pub(crate) const TILE: f64 = 240.0;
/// The largest output side an ask may have, in logical pixels.
const MAX_SIDE: f64 = 16384.0;
const MIN_SCALE: f64 = 0.25;
const MAX_SCALE: f64 = 8.0;

pub(crate) type Cell = (i32, i32);

/// An output as an ask names it, checked: finite, positive, bounded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Grid {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

impl Grid {
    pub(crate) fn new(x: f64, y: f64, width: f64, height: f64, scale: f32) -> Option<Self> {
        let scale = f64::from(scale);
        let sane = [x, y, width, height, scale].iter().all(|v| v.is_finite())
            && width > 0.0
            && height > 0.0
            && width <= MAX_SIDE
            && height <= MAX_SIDE
            && x.abs() < 1.0e6
            && y.abs() < 1.0e6
            && (MIN_SCALE..=MAX_SCALE).contains(&scale);
        sane.then_some(Self {
            x,
            y,
            width,
            height,
            scale,
        })
    }

    fn columns(&self) -> i32 {
        count(self.width)
    }

    fn rows(&self) -> i32 {
        count(self.height)
    }

    /// The cells a layout rectangle touches, added to `into`.
    pub(crate) fn cells_of(&self, rect: Rect, into: &mut BTreeSet<Cell>) {
        if !rect.is_finite() {
            return;
        }
        let first = |from: f64, origin: f64| ((from - origin) / TILE).floor().max(0.0);
        let last = |to: f64, origin: f64, count: i32| {
            ((to - origin) / TILE).floor().min(f64::from(count) - 1.0)
        };
        let (left, top) = (first(rect.x0, self.x), first(rect.y0, self.y));
        let right = last(rect.x1, self.x, self.columns());
        let bottom = last(rect.y1, self.y, self.rows());
        #[expect(
            clippy::cast_possible_truncation,
            reason = "bounded by the grid's cell counts"
        )]
        for row in top as i32..=bottom as i32 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded by the grid's cell counts"
            )]
            for column in left as i32..=right as i32 {
                into.insert((column, row));
            }
        }
    }

    /// The cell's place in the output's logical pixels: x, y, width, height.
    pub(crate) fn place(&self, (column, row): Cell) -> (f64, f64, f64, f64) {
        let x = f64::from(column) * TILE;
        let y = f64::from(row) * TILE;
        (
            x,
            y,
            TILE.min(self.width - x).max(0.0),
            TILE.min(self.height - y).max(0.0),
        )
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a side is at most 16384 pixels"
)]
fn count(side: f64) -> i32 {
    (side / TILE).ceil() as i32
}

/// The path of an outline for tiny-skia; `None` when it has no area.
pub(crate) fn path_of(outline: &Outline) -> Option<tiny_skia::Path> {
    let mut builder = PathBuilder::new();
    #[expect(clippy::cast_possible_truncation, reason = "tiny-skia paths are f32")]
    let point = |p: Point| (p.x as f32, p.y as f32);
    for element in outline.path.elements() {
        match *element {
            PathEl::MoveTo(p) => builder.move_to(point(p).0, point(p).1),
            PathEl::LineTo(p) => builder.line_to(point(p).0, point(p).1),
            PathEl::QuadTo(c, p) => builder.quad_to(point(c).0, point(c).1, point(p).0, point(p).1),
            PathEl::CurveTo(a, b, p) => builder.cubic_to(
                point(a).0,
                point(a).1,
                point(b).0,
                point(b).1,
                point(p).0,
                point(p).1,
            ),
            PathEl::ClosePath => builder.close(),
        }
    }
    builder.finish()
}

/// What a tile shows: the elements, and the preview over them.
pub(crate) struct Scene<'a> {
    pub elements: &'a [Arc<Element>],
    /// A text being typed, on top of the elements.
    pub typing: Option<&'a Arc<Element>>,
    pub preview: Option<&'a Drawn>,
}

/// The preview as a job draws it.
pub(crate) struct Drawn {
    path: tiny_skia::Path,
    preview: Preview,
    rule: FillRule,
    bounds: Rect,
    contours: Vec<Vec<Point>>,
}

/// Whether what is drawn of `kind` reaches into `area`. A shape is tested against its contours,
/// so a tile inside a hollow one is left out; a stroke or a text against its bounds.
fn reaches(kind: &Kind, contours: &[Vec<Point>], rule: FillRule, bounds: Rect, area: Rect) -> bool {
    touches(bounds, area)
        && (matches!(kind, Kind::Freehand(_) | Kind::Text(_))
            || geometry::reaches(contours, rule, area))
}

fn paint(
    pixmap: &mut PixmapMut<'_>,
    path: &tiny_skia::Path,
    rule: FillRule,
    rgb: [u8; 3],
    opacity: f64,
    transform: Transform,
) {
    let mut paint = Paint::default();
    #[expect(clippy::cast_possible_truncation, reason = "a colour channel is f32")]
    let alpha = opacity.clamp(0.0, 1.0) as f32;
    let mut color = Color::from_rgba8(rgb[0], rgb[1], rgb[2], 255);
    color.apply_opacity(alpha);
    paint.set_color(color);
    paint.anti_alias = true;
    let rule = match rule {
        FillRule::NonZero => SkiaRule::Winding,
        FillRule::EvenOdd => SkiaRule::EvenOdd,
    };
    pixmap.fill_path(path, &paint, rule, transform, None);
}

fn draw_text(pixmap: &mut PixmapMut<'_>, transform: Transform, element: &Element, text: &Text) {
    let Some(place) = text.placement() else {
        return;
    };
    let [red, green, blue] = element.style.rgb.map(|c| f32::from(c) / 255.0);
    #[expect(clippy::cast_possible_truncation, reason = "a colour channel is f32")]
    let alpha = element.style.opacity.clamp(0.0, 1.0) as f32;
    text::raster::draw(
        pixmap,
        transform,
        &Painted {
            layout: &text.layout,
            place,
            color: [red, green, blue, alpha],
            background: element.style.filled.then_some(element.style.roundness),
        },
    );
}

/// The pixels of one tile, `None` when nothing reaches it.
pub(crate) fn tile(
    scene: &Scene<'_>,
    grid: &Grid,
    cell: Cell,
    spare: &mut Spare,
) -> Option<Pixels> {
    let (x, y, width, height) = grid.place(cell);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a side is at most 16384 * 8 pixels"
    )]
    let (wide, high) = (
        (width * grid.scale).round() as u32,
        (height * grid.scale).round() as u32,
    );
    if wide == 0 || high == 0 {
        return None;
    }
    let area = Rect::new(
        grid.x + x,
        grid.y + y,
        grid.x + x + width,
        grid.y + y + height,
    );
    // anti-aliasing reaches a device pixel past an edge, and the contours stray by their tolerance
    let near = area.inflate(2.0 / grid.scale.min(1.0), 2.0 / grid.scale.min(1.0));
    let touching: Vec<&Arc<Element>> = scene
        .elements
        .iter()
        .chain(scene.typing)
        .filter(|element| {
            reaches(
                &element.kind,
                &element.contours,
                element.rule,
                element.bounds,
                near,
            )
        })
        .collect();
    let preview = scene.preview.filter(|drawn| {
        reaches(
            &drawn.preview.kind,
            &drawn.contours,
            drawn.rule,
            drawn.bounds,
            near,
        )
    });
    if touching.is_empty() && preview.is_none() {
        return None;
    }
    // drawn into the buffer the tile is handed on in: a pixmap of its own would be copied
    let bytes = usize::try_from(u64::from(wide) * u64::from(high) * 4).ok()?;
    let mut rgba = spare.take(bytes);
    let mut pixmap = PixmapMut::from_bytes(Arc::get_mut(&mut rgba)?, wide, high)?;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "tiny-skia transforms are f32"
    )]
    let transform = {
        let scale = grid.scale as f32;
        Transform::from_row(
            scale,
            0.0,
            0.0,
            scale,
            -(area.x0 as f32) * scale,
            -(area.y0 as f32) * scale,
        )
    };
    for element in touching {
        if let Kind::Text(text) = &element.kind {
            draw_text(&mut pixmap, transform, element, text);
        } else if let Some(path) = &element.path {
            paint(
                &mut pixmap,
                path,
                element.rule,
                element.style.rgb,
                element.style.opacity,
                transform,
            );
        }
    }
    if let Some(drawn) = preview {
        paint(
            &mut pixmap,
            &drawn.path,
            drawn.rule,
            drawn.preview.style.rgb,
            drawn.preview.style.opacity,
            transform,
        );
    }
    Pixels::from_shared(wide, high, rgba)
}

fn touches(a: Rect, b: Rect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}

/// The preview as a job draws it.
pub(crate) fn drawn_preview(preview: Preview) -> Option<Drawn> {
    let outline = geometry::outline(&preview.kind, &preview.style);
    let bounds = outline.bounds()?;
    // a stroke is tested by its bounds, and its contours grow with it
    let contours = if matches!(preview.kind, Kind::Freehand(_)) {
        Vec::new()
    } else {
        geometry::contours(&outline)
    };
    Some(Drawn {
        path: path_of(&outline)?,
        contours,
        rule: outline.rule,
        bounds,
        preview,
    })
}

/// The cells a scene reaches on `grid`.
pub(crate) fn reached(scene: &Scene<'_>, grid: &Grid) -> BTreeSet<Cell> {
    let mut cells = BTreeSet::new();
    for element in scene.elements.iter().chain(scene.typing) {
        grid.cells_of(element.bounds, &mut cells);
    }
    if let Some(drawn) = scene.preview {
        grid.cells_of(drawn.bounds, &mut cells);
    }
    cells
}

/// The buffers of replaced tiles, for a job to draw into again: a fresh buffer costs a page fault
/// for each page it is first written to. A buffer is taken only while nobody else holds it, so no
/// answer or picture of it is alive; the rest go with the job.
#[derive(Debug, Default)]
pub(crate) struct Spare(Vec<Arc<[u8]>>);

impl Spare {
    pub(crate) fn new(buffers: Vec<Arc<[u8]>>) -> Self {
        Self(buffers)
    }

    /// `len` zero bytes: a spare buffer nobody else holds, or a new one.
    fn take(&mut self, len: usize) -> Arc<[u8]> {
        let free = self
            .0
            .iter_mut()
            .position(|buffer| buffer.len() == len && Arc::get_mut(buffer).is_some());
        if let Some(at) = free {
            let mut buffer = self.0.swap_remove(at);
            if let Some(bytes) = Arc::get_mut(&mut buffer) {
                bytes.fill(0);
                return buffer;
            }
        }
        std::iter::repeat_n(0, len).collect()
    }
}

/// The buffers of the tiles in `old` that `new` doesn't keep.
pub(crate) fn replaced(
    old: BTreeMap<Cell, Pixels>,
    new: &BTreeMap<Cell, Pixels>,
) -> impl Iterator<Item = Arc<[u8]>> + '_ {
    old.into_iter()
        .filter(|(cell, pixels)| {
            !new.get(cell)
                .is_some_and(|kept| std::ptr::eq(kept.rgba(), pixels.rgba()))
        })
        .map(|(_, pixels)| pixels.into_shared())
}

/// The tiles of one ask after a job.
#[derive(Debug, Default)]
pub(crate) struct Rastered {
    pub tiles: BTreeMap<Cell, Pixels>,
}

/// Draws the `dirty` cells of `grid` over `previous`, or every cell the scene reaches when
/// `previous` is `None`. A cell with nothing in it has no tile.
pub(crate) fn rasterise(
    scene: &Scene<'_>,
    grid: &Grid,
    previous: Option<BTreeMap<Cell, Pixels>>,
    dirty: &BTreeSet<Cell>,
    spare: &mut Spare,
) -> Rastered {
    let (mut tiles, cells) = match previous {
        Some(tiles) => (tiles, dirty.clone()),
        None => (BTreeMap::new(), reached(scene, grid)),
    };
    for cell in cells {
        match tile(scene, grid, cell, spare) {
            Some(pixels) => {
                tiles.insert(cell, pixels);
            }
            None => {
                tiles.remove(&cell);
            }
        }
    }
    Rastered { tiles }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tiny_skia::Pixmap;

    use super::*;

    #[test]
    fn hostile_asks_make_no_grid() {
        assert!(Grid::new(f64::NAN, 0.0, 10.0, 10.0, 1.0).is_none());
        assert!(Grid::new(0.0, 0.0, 1.0e9, 10.0, 1.0).is_none());
        assert!(Grid::new(0.0, 0.0, -5.0, 10.0, 1.0).is_none());
        assert!(Grid::new(0.0, 0.0, 10.0, 10.0, 0.0).is_none());
        assert!(Grid::new(0.0, 0.0, 10.0, 10.0, f32::INFINITY).is_none());
        assert!(Grid::new(0.0, 0.0, 10.0, 10.0, 1.0e9).is_none());
    }

    fn text_element(content: &str, x: f64) -> Arc<Element> {
        let fonts: text::SharedFonts = Arc::new(std::sync::Mutex::new(text::layout::Fonts::new(
            text::layout::FontSpec::default(),
        )));
        let text = Text::new(
            &fonts,
            content,
            Point::new(x, 20.0),
            kurbo::Vec2::new(1.0, 1.0),
            24.0,
        );
        let style = geometry::Style {
            size: 24.0,
            rgb: [255, 0, 0],
            opacity: 1.0,
            roundness: 0.1,
            filled: false,
        };
        Arc::new(Element::new(&Kind::Text(text), style).expect("an element"))
    }

    #[test]
    fn a_text_is_in_the_tile_it_falls_in_and_a_typing_text_is_drawn_too() {
        let grid = Grid::new(0.0, 0.0, 480.0, 240.0, 1.0).expect("sane");
        let near = text_element("Hi", 10.0);
        let far = text_element("Hi", 300.0);
        let scene = Scene {
            elements: std::slice::from_ref(&near),
            typing: Some(&far),
            preview: None,
        };
        let made = rasterise(&scene, &grid, None, &BTreeSet::new(), &mut Spare::default());
        assert_eq!(
            made.tiles.keys().copied().collect::<Vec<_>>(),
            [(0, 0), (1, 0)]
        );
        for pixels in made.tiles.values() {
            assert!(
                pixels
                    .rgba()
                    .chunks(4)
                    .any(|p| p[3] == 255 && p[0] == 255 && p[1] == 0)
            );
        }
        let none = Scene {
            elements: &[],
            typing: None,
            preview: None,
        };
        assert!(
            rasterise(&none, &grid, None, &BTreeSet::new(), &mut Spare::default())
                .tiles
                .is_empty()
        );
    }

    fn style(size: f64, filled: bool, roundness: f64) -> geometry::Style {
        geometry::Style {
            size,
            rgb: [0, 0, 255],
            opacity: 1.0,
            roundness,
            filled,
        }
    }

    fn hollow_box() -> Kind {
        Kind::Rectangle {
            min: Point::new(10.0, 10.0),
            max: Point::new(1190.0, 950.0),
        }
    }

    /// The cells of a 5 by 4 grid off the ring round its edge.
    const INSIDE: [Cell; 6] = [(1, 1), (2, 1), (3, 1), (1, 2), (2, 2), (3, 2)];

    #[test]
    fn the_inside_of_a_hollow_shape_has_no_tiles_drawn_or_in_progress() {
        let grid = Grid::new(0.0, 0.0, 1200.0, 960.0, 1.0).expect("sane");
        let drawn = Arc::new(Element::new(&hollow_box(), style(5.0, false, 0.0)).expect("drawn"));
        let in_progress = drawn_preview(Preview {
            kind: hollow_box(),
            style: style(5.0, false, 0.0),
        })
        .expect("a preview");
        let scenes = [
            Scene {
                elements: std::slice::from_ref(&drawn),
                typing: None,
                preview: None,
            },
            Scene {
                elements: &[],
                typing: None,
                preview: Some(&in_progress),
            },
        ];
        for scene in &scenes {
            let made = rasterise(scene, &grid, None, &BTreeSet::new(), &mut Spare::default());
            assert_eq!(made.tiles.len(), 20 - INSIDE.len());
            assert!(INSIDE.iter().all(|cell| !made.tiles.contains_key(cell)));
        }
    }

    #[test]
    fn a_spare_buffer_is_drawn_into_only_while_nobody_else_holds_it() {
        let grid = Grid::new(0.0, 0.0, 240.0, 240.0, 1.0).expect("sane");
        let small = Kind::Rectangle {
            min: Point::new(100.0, 100.0),
            max: Point::new(140.0, 140.0),
        };
        let element = Arc::new(Element::new(&small, style(5.0, false, 0.0)).expect("drawn"));
        let scene = Scene {
            elements: std::slice::from_ref(&element),
            typing: None,
            preview: None,
        };
        let stale = || -> Arc<[u8]> { std::iter::repeat_n(0xaa, 240 * 240 * 4).collect() };
        // shown: the picture the runtime keeps while an answer holds the tile
        let shown = stale();
        let picture =
            atria_core::ImageAnswer(Pixels::from_shared(240, 240, Arc::clone(&shown))).picture();
        let free = stale();
        let free_at = free.as_ptr();
        let mut spare = Spare::new(vec![Arc::clone(&shown), free]);

        let drawn = tile(&scene, &grid, (0, 0), &mut spare).expect("a tile");
        assert_eq!(
            drawn.rgba().as_ptr(),
            free_at,
            "the free buffer is drawn into"
        );
        assert_eq!(
            drawn.rgba().get(..4),
            Some(&[0, 0, 0, 0][..]),
            "and cleared first"
        );
        assert!(
            shown.iter().all(|byte| *byte == 0xaa),
            "the shown one is left alone"
        );
        let again = tile(&scene, &grid, (0, 0), &mut spare).expect("a tile");
        assert_ne!(
            again.rgba().as_ptr(),
            shown.as_ptr(),
            "not even when it is the last"
        );
        drop(picture);
    }

    /// Whether `element` alone paints a pixel of `cell`.
    fn paints(element: &Element, grid: &Grid, cell: Cell) -> bool {
        let (x, y, width, height) = grid.place(cell);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a tile of a test grid"
        )]
        let (wide, high) = (
            (width * grid.scale).round() as u32,
            (height * grid.scale).round() as u32,
        );
        let (Some(mut pixmap), Some(path)) = (Pixmap::new(wide, high), &element.path) else {
            return false;
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "tiny-skia transforms are f32"
        )]
        let transform = Transform::from_row(
            grid.scale as f32,
            0.0,
            0.0,
            grid.scale as f32,
            -(x * grid.scale) as f32,
            -(y * grid.scale) as f32,
        );
        paint(
            &mut pixmap.as_mut(),
            path,
            element.rule,
            [0, 0, 255],
            1.0,
            transform,
        );
        pixmap.data().chunks(4).any(|pixel| pixel[3] != 0)
    }

    fn shape() -> impl Strategy<Value = Kind> {
        let point = || (-200.0..1400.0, -200.0..1200.0).prop_map(|(x, y)| Point::new(x, y));
        prop_oneof![
            (point(), point(), any::<bool>()).prop_map(|(from, to, arrow)| Kind::Segment {
                from,
                to,
                arrow
            }),
            (point(), point(), point()).prop_map(|(a, b, c)| Kind::Triangle([a, b, c])),
            (point(), point()).prop_map(|(a, b)| Kind::Rectangle {
                min: Point::new(a.x.min(b.x), a.y.min(b.y)),
                max: Point::new(a.x.max(b.x), a.y.max(b.y)),
            }),
            (point(), 0.0..800.0, 0.0..800.0).prop_map(|(center, x, y)| Kind::Ellipse {
                center,
                radii: kurbo::Vec2::new(x, y),
            }),
        ]
    }

    proptest! {
        #[test]
        fn a_tile_left_out_has_none_of_the_shapes_pixels(
            kind in shape(),
            size in 1.0_f64..100.0,
            filled in any::<bool>(),
            roundness in 0.0_f64..=1.0,
            scale in prop::sample::select(vec![0.5_f32, 1.0, 1.25, 2.0]),
        ) {
            let Some(element) = Element::new(&kind, style(size, filled, roundness)) else {
                return Ok(());
            };
            let grid = Grid::new(0.0, 0.0, 1200.0, 960.0, scale).expect("sane");
            let element = Arc::new(element);
            let scene = Scene { elements: std::slice::from_ref(&element), typing: None, preview: None };
            for row in 0..4 {
                for column in 0..5 {
                    if tile(&scene, &grid, (column, row), &mut Spare::default()).is_none() {
                        prop_assert!(!paints(&element, &grid, (column, row)), "cell {column},{row}");
                    }
                }
            }
        }
    }

    proptest! {
        #[test]
        fn a_hostile_rectangle_touches_a_bounded_number_of_cells(
            x in any::<f64>(), y in any::<f64>(), width in any::<f64>(), height in any::<f64>(),
        ) {
            let grid = Grid::new(0.0, 0.0, 3840.0, 2160.0, 2.0).expect("sane");
            let mut cells = BTreeSet::new();
            grid.cells_of(Rect::new(x, y, width, height), &mut cells);
            prop_assert!(cells.len() <= 16 * 9);
        }

        #[test]
        fn a_hostile_ask_never_makes_more_tiles_than_its_grid(
            x in any::<f64>(), y in any::<f64>(), width in any::<f64>(), height in any::<f64>(), scale in any::<f32>(),
        ) {
            if let Some(grid) = Grid::new(x, y, width, height, scale) {
                let scene = Scene { elements: &[], typing: None, preview: None };
                let made = rasterise(&scene, &grid, None, &BTreeSet::new(), &mut Spare::default());
                prop_assert!(made.tiles.is_empty());
            }
        }
    }
}
