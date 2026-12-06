//! The sketch service: the documents, and the tiles rastered from them one job at a time.
//!
//! The handlers do constant work per event: they update the model and note the damage. A raster
//! job runs on the blocking pool over the damage noted since the previous job, and the next one
//! waits until the windows that show the drawing have presented a frame, or [`GATE`] has passed,
//! so a fast pointer costs one raster per frame instead of one per event.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::future::{Future, ready};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::definition::{
    KeyboardModifiers, Length, PointerEventButton, PointerEventKind, PointerScrollSource,
};
use atria_core::ui::Ui;
use atria_core::{ImageAnswer, Pixels};
use kurbo::Point;
use tokio::sync::oneshot;

use crate::model::{Action, Adjusted as Change, Button, Cancelled, Modifiers, Model, Snapshot};
use crate::options::Options;
use crate::raster::{self, Cell, Grid, Scene};
use crate::stepping::Source;
use crate::view::{
    Adjusted, Cancel, Clear, NothingToCancel, PointerEvent, Redo, ScrollEvent, SetActive,
    SetCanvas, SetColor, SetFilled, SetModifiers, SetTool, SketchTile, SketchView, Tiles,
    ToggleEraser, Undo,
};

/// The longest a raster job waits for a presented frame.
pub(crate) const GATE: Duration = Duration::from_millis(33);

/// What the service keeps across its runs: the options and the way to the platform that tells
/// when a frame was presented. A clone shares the options.
#[derive(Debug, Clone)]
pub struct SketchConfig {
    options: Arc<OnceLock<Options>>,
    ui: Ui,
}

impl SketchConfig {
    /// A config with `options`.
    #[must_use]
    pub fn new(options: Options, ui: Ui) -> Self {
        Self {
            options: Arc::new(OnceLock::from(options)),
            ui,
        }
    }

    /// A config whose options are set once by [`set_options`](Self::set_options), the defaults
    /// until then.
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        Self {
            options: Arc::new(OnceLock::new()),
            ui,
        }
    }

    /// Sets the options of a config made by [`system`](Self::system), once; copies of the config
    /// share them. Later calls change nothing.
    pub fn set_options(&self, options: Options) {
        // set once: the first answer stands
        let _kept = self.options.set(options);
    }

    fn options(&self) -> Options {
        self.options.get().cloned().unwrap_or_default()
    }
}

type Key = (u64, u64, u64, u64, u32);

fn key(asked: &Tiles) -> Key {
    (
        asked.x.0.to_bits(),
        asked.y.0.to_bits(),
        asked.width.0.to_bits(),
        asked.height.0.to_bits(),
        asked.scale.to_bits(),
    )
}

fn grid_of(asked: &Tiles) -> Option<Grid> {
    Grid::new(asked.x.0, asked.y.0, asked.width.0, asked.height.0, asked.scale)
}

#[derive(Debug, Clone, PartialEq)]
struct Asks(Vec<Tiles>);

/// What one job made.
struct Done {
    results: Vec<(Key, Tiles, BTreeMap<Cell, Pixels>)>,
}

/// The sketch service.
#[derive(Debug)]
pub struct Sketch {
    model: Model,
    ui: Ui,
    asks: Vec<Tiles>,
    /// The tiles of each ask, which a job's result replaces.
    tiles: HashMap<Key, BTreeMap<Cell, Pixels>>,
    running: bool,
    gating: bool,
}

impl Service for Sketch {
    const NAME: &'static str = "sketch";
    /// A press and its release must both arrive while a raster job runs.
    const QUEUE: usize = 256;
    type Config = SketchConfig;
    type State = Snapshot;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<SketchView>()
            .query::<Tiles>()
            .event::<Adjusted>()
            .event::<NothingToCancel>()
            .action(Self::pointer_event)
            .action(Self::scroll_event)
            .action(Self::set_modifiers)
            .action(Self::undo)
            .action(Self::redo)
            .action(Self::cancel)
            .action(Self::toggle_eraser)
            .action(Self::set_filled)
            .action(Self::set_tool)
            .action(Self::set_color)
            .action(Self::set_canvas)
            .action(Self::set_active)
            .action(Self::clear);
    }

    fn start(config: &SketchConfig, ctx: &mut Ctx<Self>) -> impl Future<Output = Result<Self, Infallible>> {
        let model = Model::new(config.options());
        ctx.publish(model.snapshot());
        ready(Ok(Self {
            model,
            ui: config.ui.clone(),
            asks: Vec::new(),
            tiles: HashMap::new(),
            running: false,
            gating: false,
        }))
    }

    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        let asks: Vec<Tiles> = needs.queries::<Tiles>().cloned().collect();
        if !asks.is_empty() {
            work.hold_with("asks", Asks(asks), Self::asked, Self::forgotten);
        }
        work
    }
}

fn modifiers_of(modifiers: KeyboardModifiers) -> Modifiers {
    Modifiers {
        shift: modifiers.shift,
        alt: modifiers.alt,
        control: modifiers.control,
    }
}

impl Sketch {
    fn asked(&mut self, asks: &Asks, ctx: &mut Ctx<Self>) {
        self.asks.clone_from(&asks.0);
        let live: Vec<Key> = self.asks.iter().map(key).collect();
        self.tiles.retain(|asked, _| live.contains(asked));
        self.kick(ctx);
    }

    /// No window asks any more: the tiles go, the document stays.
    fn forgotten(&mut self, _ctx: &mut Ctx<Self>) {
        self.asks.clear();
        self.tiles.clear();
    }

    /// Publishes what the view shows, and starts a job for the damage.
    fn after(&mut self, ctx: &mut Ctx<Self>) {
        let snapshot = self.model.snapshot();
        if *ctx.published() != snapshot {
            ctx.publish(snapshot);
        }
        self.kick(ctx);
    }

    fn pointer_event(&mut self, event: PointerEvent, ctx: &mut Ctx<Self>) {
        let action = match event.kind {
            PointerEventKind::Down => Action::Down,
            PointerEventKind::Up => Action::Up,
            PointerEventKind::Move => Action::Move,
            PointerEventKind::Cancel => Action::Cancel,
        };
        let button = match event.button {
            PointerEventButton::Left => Button::Left,
            PointerEventButton::Middle => Button::Middle,
            PointerEventButton::Back => Button::Back,
            PointerEventButton::Forward => Button::Forward,
            PointerEventButton::Right | PointerEventButton::Other => Button::Other,
        };
        let at = Point::new(event.x.0, event.y.0);
        self.model
            .pointer(action, button, at, modifiers_of(event.modifiers), Instant::now());
        self.after(ctx);
    }

    fn scroll_event(&mut self, event: ScrollEvent, ctx: &mut Ctx<Self>) {
        let source = match event.source {
            PointerScrollSource::Wheel => Source::Wheel,
            PointerScrollSource::Finger => Source::Finger,
            PointerScrollSource::Continuous => Source::Continuous,
        };
        let adjusted = self.model.scroll(
            event.delta,
            source,
            event.stopped,
            modifiers_of(event.modifiers),
            Instant::now(),
        );
        self.report(adjusted, ctx);
        self.after(ctx);
    }

    fn report(&mut self, adjusted: Option<Change>, ctx: &mut Ctx<Self>) {
        if let Some(adjusted) = adjusted {
            ctx.emit(Adjusted {
                property: adjusted.property,
                value: adjusted.value,
                default: adjusted.default,
            });
        }
    }

    fn set_modifiers(&mut self, set: SetModifiers, ctx: &mut Ctx<Self>) {
        self.model.set_modifiers(modifiers_of(set.modifiers));
        self.after(ctx);
    }

    fn undo(&mut self, _: Undo, ctx: &mut Ctx<Self>) {
        self.model.undo();
        self.after(ctx);
    }

    fn redo(&mut self, _: Redo, ctx: &mut Ctx<Self>) {
        self.model.redo();
        self.after(ctx);
    }

    fn cancel(&mut self, _: Cancel, ctx: &mut Ctx<Self>) {
        if self.model.cancel() == Cancelled::Nothing {
            ctx.emit(NothingToCancel);
        }
        self.after(ctx);
    }

    fn toggle_eraser(&mut self, _: ToggleEraser, ctx: &mut Ctx<Self>) {
        self.model.toggle_eraser();
        self.after(ctx);
    }

    fn set_filled(&mut self, set: SetFilled, ctx: &mut Ctx<Self>) {
        let adjusted = self.model.set_filled(set.filled);
        self.report(adjusted, ctx);
        self.after(ctx);
    }

    fn set_tool(&mut self, set: SetTool, ctx: &mut Ctx<Self>) {
        self.model.set_tool(set.tool);
        self.after(ctx);
    }

    fn set_color(&mut self, set: SetColor, ctx: &mut Ctx<Self>) {
        let color = set.color;
        self.model
            .set_color([color.red, color.green, color.blue], f64::from(color.alpha) / 255.0);
        self.after(ctx);
    }

    fn set_canvas(&mut self, set: SetCanvas, ctx: &mut Ctx<Self>) {
        self.model.set_canvas(set.canvas);
        self.after(ctx);
    }

    fn set_active(&mut self, set: SetActive, ctx: &mut Ctx<Self>) {
        self.model.set_active(set.active);
        self.after(ctx);
    }

    fn clear(&mut self, clear: Clear, ctx: &mut Ctx<Self>) {
        self.model.clear(clear.canvas);
        self.after(ctx);
    }

    /// Starts a job when none runs, the gate is open and something is to draw.
    fn kick(&mut self, ctx: &mut Ctx<Self>) {
        if self.running || self.gating || !(self.model.has_damage() || self.asks.iter().any(|a| !self.tiles.contains_key(&key(a)))) {
            return;
        }
        if self.asks.is_empty() {
            // nobody asks: what changed needs no raster, and a later ask draws it all
            self.model.take_damage();
            return;
        }
        self.model.flush();
        let scene = self.model.scene();
        let preview = self.model.preview();
        let damage = self.model.take_damage();
        let asks: Vec<(Key, Tiles, Option<BTreeMap<Cell, Pixels>>)> = self
            .asks
            .iter()
            .map(|asked| {
                let previous = damage.as_ref().and_then(|_| self.tiles.get(&key(asked)).cloned());
                (key(asked), asked.clone(), previous)
            })
            .collect();
        self.running = true;
        ctx.spawn_blocking(
            move || {
                let drawn = preview.and_then(raster::drawn_preview);
                let scene = Scene {
                    elements: &scene,
                    preview: drawn.as_ref(),
                };
                let mut results = Vec::new();
                for (asked_key, asked, previous) in asks {
                    let Some(grid) = grid_of(&asked) else {
                        results.push((asked_key, asked, BTreeMap::new()));
                        continue;
                    };
                    let mut dirty = std::collections::BTreeSet::new();
                    for rect in damage.iter().flatten() {
                        grid.cells_of(*rect, &mut dirty);
                    }
                    let rastered = raster::rasterise(&scene, &grid, previous, &dirty);
                    results.push((asked_key, asked, rastered.tiles));
                }
                Done { results }
            },
            Self::job_done,
        );
    }

    fn job_done(&mut self, done: Done, ctx: &mut Ctx<Self>) {
        for (asked_key, asked, tiles) in done.results {
            if !self.asks.iter().any(|a| key(a) == asked_key) {
                continue;
            }
            let answer: Vec<SketchTile> = grid_of(&asked)
                .map(|grid| {
                    tiles
                        .iter()
                        .map(|(cell, pixels)| {
                            let (x, y, width, height) = grid.place(*cell);
                            SketchTile {
                                x: Length(x),
                                y: Length(y),
                                width: Length(width),
                                height: Length(height),
                                image: ImageAnswer(Some(pixels.clone())),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.tiles.insert(asked_key, tiles);
            if ctx.needs().queries::<Tiles>().any(|a| *a == asked) {
                ctx.answer(&asked, answer);
            }
        }
        self.running = false;
        self.gating = true;
        ctx.spawn(gate(self.ui.clone()), Self::gate_open);
    }

    fn gate_open(&mut self, (): (), ctx: &mut Ctx<Self>) {
        self.gating = false;
        self.kick(ctx);
    }
}

/// Resolves once the windows that show the drawing have presented a frame, or after [`GATE`].
/// A window that isn't shown, or whose frame was discarded, ends it at once.
async fn gate(ui: Ui) {
    let (done, presented) = oneshot::channel();
    ui.tell(move |platform| {
        platform.after_presented(
            "Sketch",
            Box::new(move |_presented| {
                // the wait may have ended on the fallback
                let _ended = done.send(());
            }),
        );
    });
    tokio::select! {
        _ = presented => {}
        () = tokio::time::sleep(GATE) => {}
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use atria_core::definition::{Service as _, check_generated};

    use super::*;

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Sketch::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }
}
