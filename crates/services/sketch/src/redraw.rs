//! An incremental redraw, job after job, equals a full redraw of the same scene.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_core::Pixels;
use kurbo::Point;
use proptest::prelude::*;

use crate::model::{Action, Button, Model, Modifiers, Property};
use crate::options::Options;
use crate::raster::{self, Cell, Grid, Scene};
use crate::stepping::Source;
use crate::tool::Tool;

#[derive(Debug, Clone)]
enum Event {
    Pointer(Action, Button, f64, f64),
    Modifiers(Modifiers),
    Scroll(f64, Modifiers),
    Step(Property, i32),
    Tool(Tool),
    Key(&'static str),
    Undo,
    Redo,
    Clear(&'static str),
    SetCanvas(&'static str),
    Discard(&'static str),
    Color([u8; 3], f64),
    Filled(bool),
    SelectAll,
    DeleteSelection,
    Cancel,
    ToggleEraser,
    Active(bool),
    Wait(u64),
}

fn modifiers() -> impl Strategy<Value = Modifiers> {
    (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(shift, alt, control)| Modifiers {
        shift,
        alt,
        control,
    })
}

fn tool() -> impl Strategy<Value = Tool> {
    prop_oneof![
        Just(Tool::Pen),
        Just(Tool::Line),
        Just(Tool::Arrow),
        Just(Tool::Triangle),
        Just(Tool::Rectangle),
        Just(Tool::Ellipse),
        Just(Tool::Text),
        Just(Tool::Eraser),
        Just(Tool::Select),
    ]
}

/// The few names the events use, so canvases are edited, cleared and discarded after one another.
const CANVASES: [&str; 3] = ["desktop", "a", "b"];

fn canvas() -> impl Strategy<Value = &'static str> {
    prop::sample::select(CANVASES.to_vec())
}

fn event() -> impl Strategy<Value = Event> {
    let action = prop_oneof![
        3 => Just(Action::Move),
        2 => Just(Action::Down),
        2 => Just(Action::Up),
        1 => Just(Action::Cancel),
    ];
    let button = prop_oneof![
        4 => Just(Button::Left),
        1 => Just(Button::Middle),
        1 => Just(Button::Other),
    ];
    let property = prop_oneof![
        Just(Property::Size),
        Just(Property::Opacity),
        Just(Property::Roundness),
        Just(Property::Fill),
        Just(Property::Background),
    ];
    let key = prop_oneof![Just("a"), Just("W"), Just(" "), Just("\n")];
    prop_oneof![
        12 => (action, button, -40.0..440.0, -40.0..340.0)
            .prop_map(|(a, b, x, y)| Event::Pointer(a, b, x, y)),
        3 => modifiers().prop_map(Event::Modifiers),
        2 => (-300.0..300.0, modifiers()).prop_map(|(d, m)| Event::Scroll(d, m)),
        1 => (property, -3..4).prop_map(|(p, s)| Event::Step(p, s)),
        3 => tool().prop_map(Event::Tool),
        2 => key.prop_map(Event::Key),
        2 => Just(Event::Undo),
        2 => Just(Event::Redo),
        1 => canvas().prop_map(Event::Clear),
        2 => canvas().prop_map(Event::SetCanvas),
        1 => canvas().prop_map(Event::Discard),
        1 => (any::<[u8; 3]>(), 0.0..1.0).prop_map(|(c, a)| Event::Color(c, a)),
        1 => any::<bool>().prop_map(Event::Filled),
        1 => Just(Event::SelectAll),
        1 => Just(Event::DeleteSelection),
        1 => Just(Event::Cancel),
        1 => Just(Event::ToggleEraser),
        1 => any::<bool>().prop_map(Event::Active),
        2 => (0..500u64).prop_map(Event::Wait),
    ]
}

struct Run {
    model: Model,
    now: Instant,
    modifiers: Modifiers,
    grids: Vec<Grid>,
    /// The tiles each canvas has, per grid: what a window that asks for it keeps.
    tiles: HashMap<&'static str, Vec<Option<BTreeMap<Cell, Pixels>>>>,
    /// The buffers of the tiles the last job replaced, as `Sketch` keeps them.
    spare: Vec<Arc<[u8]>>,
}

impl Run {
    fn new() -> Self {
        let grids: Vec<Grid> = [1.0, 2.0]
            .into_iter()
            .map(|scale| Grid::new(0.0, 0.0, 400.0, 300.0, scale).expect("sane"))
            .collect();
        Self {
            model: Model::new(Options::default()),
            now: Instant::now(),
            modifiers: Modifiers::default(),
            tiles: HashMap::new(),
            spare: Vec::new(),
            grids,
        }
    }

    fn apply(&mut self, event: &Event) {
        self.now += Duration::from_millis(7);
        let model = &mut self.model;
        match event {
            Event::Pointer(action, button, x, y) => {
                model.pointer(
                    *action,
                    *button,
                    Point::new(*x, *y),
                    self.modifiers,
                    self.now,
                );
            }
            Event::Modifiers(modifiers) => {
                self.modifiers = *modifiers;
                model.set_modifiers(*modifiers);
            }
            Event::Scroll(delta, modifiers) => {
                self.modifiers = *modifiers;
                model.scroll(*delta, Source::Wheel, false, *modifiers, self.now);
            }
            Event::Step(property, steps) => {
                model.step(*property, *steps);
            }
            Event::Tool(tool) => model.set_tool(*tool),
            Event::Key(text) => {
                model.key(text, self.modifiers);
            }
            Event::Undo => model.undo(),
            Event::Redo => model.redo(),
            Event::Clear(canvas) => model.clear(canvas),
            Event::SetCanvas(canvas) => model.set_canvas(canvas),
            Event::Discard(canvas) => model.discard(canvas),
            Event::Color(rgb, alpha) => model.set_color(*rgb, *alpha),
            Event::Filled(filled) => {
                model.set_filled(*filled);
            }
            Event::SelectAll => model.select_all(),
            Event::DeleteSelection => model.delete_selection(),
            Event::Cancel => {
                model.cancel();
            }
            Event::ToggleEraser => model.toggle_eraser(),
            Event::Active(active) => model.set_active(*active),
            Event::Wait(millis) => self.now += Duration::from_millis(*millis),
        }
    }

    /// One job the way `Sketch::kick` runs it, for a window per canvas and grid; each canvas is
    /// checked against its full render.
    fn job(&mut self) -> Result<(), String> {
        self.model.flush();
        let edited = self.model.canvas().to_owned();
        let preview = self.model.preview();
        let typing = self.model.typing();
        let mut damage = self.model.take_damage();
        let drawn = preview.and_then(raster::drawn_preview);
        let mut spare = raster::Spare::new(std::mem::take(&mut self.spare));
        let mut retired = Vec::new();
        for canvas in CANVASES {
            let elements = self.model.scene(canvas);
            let shown = canvas == edited;
            let scene = Scene {
                elements: &elements,
                typing: typing.as_ref().filter(|_| shown),
                preview: drawn.as_ref().filter(|_| shown),
            };
            let damage = damage.remove(canvas);
            let kept_tiles = self
                .tiles
                .entry(canvas)
                .or_insert_with(|| self.grids.iter().map(|_| None).collect());
            for (grid, kept) in self.grids.iter().zip(kept_tiles) {
                // `kick` draws a canvas that has damage or no tiles, and leaves the rest alone
                let incremental = match (&damage, kept.take()) {
                    (Some(rects), previous) => {
                        let mut dirty = BTreeSet::new();
                        for rect in rects {
                            grid.cells_of(*rect, &mut dirty);
                        }
                        let old = previous.clone();
                        let made =
                            raster::rasterise(&scene, grid, previous, &dirty, &mut spare).tiles;
                        retired
                            .extend(old.into_iter().flat_map(|old| raster::replaced(old, &made)));
                        painted(made)
                    }
                    (None, Some(kept)) => kept,
                    (None, None) => painted(
                        raster::rasterise(&scene, grid, None, &BTreeSet::new(), &mut spare).tiles,
                    ),
                };
                let full = painted(
                    raster::rasterise(
                        &scene,
                        grid,
                        None,
                        &BTreeSet::new(),
                        &mut raster::Spare::default(),
                    )
                    .tiles,
                );
                if incremental != full {
                    let cells =
                        |tiles: &BTreeMap<Cell, Pixels>| tiles.keys().copied().collect::<Vec<_>>();
                    let differing: Vec<Cell> = incremental
                        .keys()
                        .chain(full.keys())
                        .copied()
                        .filter(|cell| incremental.get(cell) != full.get(cell))
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    return Err(format!(
                        "canvas {canvas} (edited: {edited}) at scale {}: cells {:?} differ (incremental {:?}, full {:?}, damage {damage:?})",
                        grid.scale,
                        differing,
                        cells(&incremental),
                        cells(&full),
                    ));
                }
                *kept = Some(incremental);
            }
        }
        self.spare = retired;
        Ok(())
    }
}

/// The tiles with a pixel in them: a tile of a box that touches a cell and paints nothing there
/// shows what no tile shows.
fn painted(mut tiles: BTreeMap<Cell, Pixels>) -> BTreeMap<Cell, Pixels> {
    tiles.retain(|_, pixels| pixels.rgba().iter().any(|byte| *byte != 0));
    tiles
}

/// Runs `events`, a job after each; the first difference as an error.
fn run(events: &[Event]) -> Result<(), String> {
    let mut run = Run::new();
    for (index, event) in events.iter().enumerate() {
        run.apply(event);
        run.job()
            .map_err(|error| format!("after event {index} ({event:?}): {error}"))?;
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("REDRAW_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(48)
    ))]

    #[test]
    fn incremental_redraws_equal_a_full_redraw(
        events in prop::collection::vec(event(), 1..60),
    ) {
        if let Err(error) = run(&events) {
            return Err(TestCaseError::fail(error));
        }
    }
}

/// Failures the property found, pinned as the shortest sequence.
mod pinned {
    use super::*;

    fn down(x: f64, y: f64) -> Event {
        Event::Pointer(Action::Down, Button::Left, x, y)
    }

    #[test]
    fn a_tool_change_during_a_stroke_redraws_the_stroke() {
        run(&[down(0.0, 0.0), Event::Tool(Tool::Line)]).expect("a full redraw");
    }

    #[test]
    fn a_colour_change_during_a_shape_redraws_the_shape() {
        run(&[
            Event::Tool(Tool::Rectangle),
            down(0.0, 0.0),
            Event::Color([0, 0, 0], 0.0),
        ])
        .expect("a full redraw");
    }

    #[test]
    fn a_stroke_released_behind_its_preview_redraws_the_preview() {
        run(&[
            down(0.0, 0.0),
            Event::Pointer(Action::Move, Button::Left, 369.0, 0.0),
            Event::Pointer(Action::Up, Button::Left, -31.0, 0.0),
        ])
        .expect("a full redraw");
    }

    #[test]
    fn a_size_step_during_a_shape_redraws_the_shape() {
        run(&[
            Event::Tool(Tool::Rectangle),
            down(100.0, 100.0),
            Event::Pointer(Action::Move, Button::Left, 200.0, 200.0),
            Event::Step(Property::Size, 8),
        ])
        .expect("a full redraw");
    }

    #[test]
    fn a_fill_during_a_shape_redraws_the_shape() {
        run(&[
            Event::Tool(Tool::Rectangle),
            down(100.0, 100.0),
            Event::Pointer(Action::Move, Button::Left, 200.0, 200.0),
            Event::Filled(true),
        ])
        .expect("a full redraw");
    }

    fn line() -> [Event; 3] {
        [
            down(10.0, 10.0),
            Event::Pointer(Action::Move, Button::Other, 300.0, 10.0),
            Event::Pointer(Action::Up, Button::Left, 300.0, 10.0),
        ]
    }

    #[test]
    fn a_canvas_switch_during_a_stroke_redraws_the_canvas_it_leaves() {
        run(&[
            down(10.0, 10.0),
            Event::Pointer(Action::Move, Button::Other, 300.0, 10.0),
            Event::SetCanvas("a"),
        ])
        .expect("a full redraw");
    }

    #[test]
    fn a_clear_of_another_canvas_redraws_it() {
        let mut events = line().to_vec();
        events.extend([Event::SetCanvas("a"), Event::Clear("desktop")]);
        run(&events).expect("a full redraw");
    }

    #[test]
    fn a_discard_of_another_canvas_redraws_it() {
        let mut events = line().to_vec();
        events.extend([Event::SetCanvas("a"), Event::Discard("desktop")]);
        run(&events).expect("a full redraw");
    }

    #[test]
    fn a_discard_of_the_edited_canvas_with_a_stroke_in_progress_redraws_it() {
        let mut events = line().to_vec();
        events.extend([
            down(10.0, 50.0),
            Event::Pointer(Action::Move, Button::Other, 300.0, 50.0),
            Event::Discard("desktop"),
        ]);
        run(&events).expect("a full redraw");
    }
}
