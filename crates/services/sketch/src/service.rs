//! The sketch service: the documents by canvas, and the tiles rastered from them one job at a time.
//!
//! The handlers do constant work per event: they update the model and note the damage. A raster
//! job runs on the blocking pool over the damage noted since the previous job, and the next one
//! waits until the windows that show the drawing have presented a frame, or committed one
//! [`AFTER_COMMIT`] ago, or [`GATE`] has passed, so a fast pointer costs one raster per frame
//! instead of one per event.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::future::{Future, ready};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::definition::{
    KeyboardModifiers, Length, PointerEventButton, PointerEventKind, PointerScrollSource,
};
use atria_core::ui::Ui;
use atria_core::{ImageAnswer, Pixels};
use kurbo::{Point, Rect};
use tokio::sync::oneshot;

use crate::document::Element;
use crate::model::{Action, Adjusted as Change, Button, Cancelled, Model, Modifiers, Snapshot};
use crate::options::Options;
use crate::raster::{self, Cell, Grid, Scene};
use crate::stepping::Source;
use crate::view::{
    Adjusted, Annotated, Cancel, Clear, DeleteSelection, Discard, KeyEvent, NothingToCancel,
    PointerEvent, Redo, ScrollEvent, SelectAll, SetActive, SetCanvas, SetColor, SetFilled,
    SetModifiers, SetTool, SketchTile, SketchView, Tiles, ToggleEraser, Undo,
};

/// The longest a raster job waits for a frame.
pub(crate) const GATE: Duration = Duration::from_millis(33);
/// How long after a commit a raster job stops waiting for the frame's presentation. A window
/// that redraws every frame (a brush cursor) commits the tiles a frame after they arrive; a job
/// started this late still ends before the next frame at 60 Hz, with most of this frame's moves.
/// At a higher rate the presentation comes first.
const AFTER_COMMIT: Duration = Duration::from_millis(11);

/// The options, which a later `set_options` replaces; `generation` counts the replacements.
#[derive(Debug)]
struct Shared {
    generation: AtomicU64,
    options: Mutex<Options>,
}

/// What the service keeps across its runs: the options and the way to the platform that tells
/// when a frame was presented. A clone shares the options.
#[derive(Debug, Clone)]
pub struct SketchConfig {
    shared: Arc<Shared>,
    ui: Ui,
}

impl SketchConfig {
    /// A config with `options`.
    #[must_use]
    pub fn new(options: Options, ui: Ui) -> Self {
        Self {
            shared: Arc::new(Shared {
                generation: AtomicU64::new(0),
                options: Mutex::new(options),
            }),
            ui,
        }
    }

    /// A config with the default options until [`set_options`](Self::set_options) says others.
    #[must_use]
    pub fn system(ui: Ui) -> Self {
        Self::new(Options::default(), ui)
    }

    /// Replaces the options, for the copies of the config too; a running service takes them with
    /// its next event. The same options change nothing.
    pub fn set_options(&self, options: Options) {
        let mut held = self
            .shared
            .options
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *held != options {
            *held = options;
            self.shared.generation.fetch_add(1, Ordering::Release);
        }
    }

    fn options(&self) -> Options {
        self.shared
            .options
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }
}

type Key = (String, u64, u64, u64, u64, u32);
/// The tiles an ask had before a job, `None` when the job draws them all.
type Previous = Option<BTreeMap<Cell, Pixels>>;

fn key(asked: &Tiles) -> Key {
    (
        asked.canvas.clone(),
        asked.x.0.to_bits(),
        asked.y.0.to_bits(),
        asked.width.0.to_bits(),
        asked.height.0.to_bits(),
        asked.scale.to_bits(),
    )
}

fn grid_of(asked: &Tiles) -> Option<Grid> {
    Grid::new(
        asked.x.0,
        asked.y.0,
        asked.width.0,
        asked.height.0,
        asked.scale,
    )
}

#[derive(Debug, Clone, PartialEq)]
struct Asks(Vec<Tiles>);

/// What a job draws for an ask.
struct Job {
    key: Key,
    asked: Tiles,
    previous: Previous,
    scene: Arc<[Arc<Element>]>,
    damage: Vec<Rect>,
    /// Whether the ask's canvas is the edited one.
    edited: bool,
}

/// What one job made.
struct Done {
    results: Vec<(Key, Tiles, BTreeMap<Cell, Pixels>)>,
}

/// The sketch service.
#[derive(Debug)]
pub struct Sketch {
    model: Model,
    config: SketchConfig,
    seen: u64,
    ui: Ui,
    asks: Vec<Tiles>,
    /// The tiles of each ask, which a job's result replaces.
    tiles: HashMap<Key, BTreeMap<Cell, Pixels>>,
    running: bool,
    gating: bool,
    /// The buffers of the tiles the last job replaced, for the next one to draw into.
    spare: Vec<Arc<[u8]>>,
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
            .function::<Annotated, _>()
            .event::<Adjusted>()
            .event::<NothingToCancel>()
            .action(Self::pointer_event)
            .action(Self::scroll_event)
            .action(Self::key_event)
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
            .action(Self::select_all)
            .action(Self::delete_selection)
            .action(Self::clear)
            .action(Self::discard);
    }

    fn start(
        config: &SketchConfig,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Infallible>> {
        let seen = config.generation();
        let model = Model::new(config.options());
        ctx.publish(model.snapshot());
        ready(Ok(Self {
            model,
            config: config.clone(),
            seen,
            ui: config.ui.clone(),
            asks: Vec::new(),
            tiles: HashMap::new(),
            running: false,
            gating: false,
            spare: Vec::new(),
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

#[expect(
    clippy::needless_pass_by_value,
    reason = "an action handler takes its action by value"
)]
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
        self.spare.clear();
    }

    /// Takes the options a reload set since the last event.
    fn sync(&mut self) {
        let generation = self.config.generation();
        if generation != self.seen {
            self.seen = generation;
            self.model.set_options(self.config.options());
        }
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
        self.sync();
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
        self.model.pointer(
            action,
            button,
            at,
            modifiers_of(event.modifiers),
            Instant::now(),
        );
        self.after(ctx);
    }

    fn scroll_event(&mut self, event: ScrollEvent, ctx: &mut Ctx<Self>) {
        self.sync();
        let source = match event.source {
            PointerScrollSource::Wheel => Source::Wheel,
            PointerScrollSource::Finger => Source::Finger,
            PointerScrollSource::Continuous => Source::Continuous,
        };
        let adjusted = self.model.scroll(
            event.delta.0,
            source,
            event.stopped,
            modifiers_of(event.modifiers),
            Instant::now(),
        );
        self.report(adjusted, ctx);
        self.after(ctx);
    }

    fn key_event(&mut self, event: KeyEvent, ctx: &mut Ctx<Self>) {
        self.sync();
        self.model.key(&event.text, modifiers_of(event.modifiers));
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
        self.model.set_color(
            [color.red, color.green, color.blue],
            f64::from(color.alpha) / 255.0,
        );
        self.after(ctx);
    }

    fn set_canvas(&mut self, set: SetCanvas, ctx: &mut Ctx<Self>) {
        self.model.set_canvas(&set.canvas);
        self.after(ctx);
    }

    fn set_active(&mut self, set: SetActive, ctx: &mut Ctx<Self>) {
        self.sync();
        self.model.set_active(set.active);
        self.after(ctx);
    }

    fn select_all(&mut self, _: SelectAll, ctx: &mut Ctx<Self>) {
        self.model.select_all();
        self.after(ctx);
    }

    fn delete_selection(&mut self, _: DeleteSelection, ctx: &mut Ctx<Self>) {
        self.model.delete_selection();
        self.after(ctx);
    }

    fn clear(&mut self, clear: Clear, ctx: &mut Ctx<Self>) {
        self.model.clear(&clear.canvas);
        self.after(ctx);
    }

    fn discard(&mut self, discard: Discard, ctx: &mut Ctx<Self>) {
        self.model.discard(&discard.canvas);
        self.after(ctx);
    }

    /// Starts a job when none runs, the gate is open and a shown canvas has something to draw.
    /// A job draws the asks whose canvas changed or has no tiles; the stroke in progress and the
    /// typed text belong to the edited canvas.
    fn kick(&mut self, ctx: &mut Ctx<Self>) {
        if self.running || self.gating {
            return;
        }
        self.model.flush();
        let asks = &self.asks;
        self.model
            .retain_damage(|canvas| asks.iter().any(|asked| asked.canvas == canvas));
        let wanted: Vec<&Tiles> = self
            .asks
            .iter()
            .filter(|asked| {
                self.model.has_damage(&asked.canvas) || !self.tiles.contains_key(&key(asked))
            })
            .collect();
        if wanted.is_empty() {
            // nothing to draw for now: the spare buffers would only take memory
            self.spare.clear();
            return;
        }
        let edited = self.model.canvas().to_owned();
        let mut scenes: HashMap<String, Arc<[Arc<Element>]>> = HashMap::new();
        for asked in &wanted {
            if !scenes.contains_key(&asked.canvas) {
                scenes.insert(asked.canvas.clone(), self.model.scene(&asked.canvas));
            }
        }
        let preview = self.model.preview();
        let typing = self.model.typing();
        let damage = self.model.take_damage();
        let asks: Vec<Job> = wanted
            .into_iter()
            .map(|asked| Job {
                key: key(asked),
                asked: asked.clone(),
                previous: self.tiles.get(&key(asked)).cloned(),
                scene: scenes.get(&asked.canvas).cloned().unwrap_or_default(),
                // every ask of a canvas draws its damage: one per output, or per scale
                damage: damage.get(&asked.canvas).cloned().unwrap_or_default(),
                edited: asked.canvas == edited,
            })
            .collect();
        self.running = true;
        let mut spare = raster::Spare::new(std::mem::take(&mut self.spare));
        ctx.spawn_blocking(
            move || {
                let drawn = preview.and_then(raster::drawn_preview);
                let mut results = Vec::new();
                for job in asks {
                    let Some(grid) = grid_of(&job.asked) else {
                        results.push((job.key, job.asked, BTreeMap::new()));
                        continue;
                    };
                    let scene = Scene {
                        elements: &job.scene,
                        typing: typing.as_ref().filter(|_| job.edited),
                        preview: drawn.as_ref().filter(|_| job.edited),
                    };
                    let mut dirty = std::collections::BTreeSet::new();
                    for rect in &job.damage {
                        grid.cells_of(*rect, &mut dirty);
                    }
                    let rastered =
                        raster::rasterise(&scene, &grid, job.previous, &dirty, &mut spare);
                    results.push((job.key, job.asked, rastered.tiles));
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
            let replaced = self.tiles.insert(asked_key.clone(), tiles);
            if let (Some(old), Some(new)) = (replaced, self.tiles.get(&asked_key)) {
                self.spare.extend(raster::replaced(old, new));
            }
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

/// Resolves once the windows that ask for tiles have presented a frame or committed one
/// [`AFTER_COMMIT`] ago, or after [`GATE`]. A window that isn't shown, or whose surface went, ends
/// it at once.
async fn gate(ui: Ui) {
    // the wait may have ended on the fallback, so a send may find no receiver
    let (committed, drawn) = oneshot::channel();
    let (shown, presented) = oneshot::channel();
    ui.tell(move |platform| {
        platform.after_answers_drawn(
            "Sketch",
            Box::new(move |_| {
                let _ended = committed.send(());
            }),
        );
        platform.after_answers_presented(
            "Sketch",
            Box::new(move |_| {
                let _ended = shown.send(());
            }),
        );
    });
    let after_commit = async {
        if drawn.await.is_ok() {
            tokio::time::sleep(AFTER_COMMIT).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        _ = presented => {}
        () = after_commit => {}
        () = tokio::time::sleep(GATE) => {
            tracing::debug!("no window that asks for tiles presented a frame within {GATE:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::ops::ControlFlow;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    use atria_core::actor::{Demand, Needs};
    use atria_core::definition::{FunctionOver as _, Service as _, check_generated};
    use atria_core::ui::{LockScreen, LockState, Platform, Presented};
    use atria_test_support::{Running, until};
    use tokio::task::LocalSet;

    use super::*;
    use crate::model::Property;
    use crate::tool::Tool;
    use crate::view::{PointerEvent, Tiles};

    /// A platform whose frames are presented at once (`present`), or never (`hold`).
    type Done = Box<dyn FnOnce(Presented) + Send>;

    struct Frames {
        presents: bool,
        /// Whether a frame is committed at once, presented or not.
        draws: bool,
        asked: Mutex<usize>,
        held: Mutex<VecDeque<Done>>,
    }

    impl Frames {
        fn ui(presents: bool) -> (Ui, Arc<Self>) {
            Self::with(presents, false)
        }

        /// Frames committed at once and never presented.
        fn drawing() -> (Ui, Arc<Self>) {
            Self::with(false, true)
        }

        fn with(presents: bool, draws: bool) -> (Ui, Arc<Self>) {
            let frames = Arc::new(Self {
                presents,
                draws,
                asked: Mutex::new(0),
                held: Mutex::default(),
            });
            let platform = Arc::clone(&frames);
            (Ui::new(move |job| job(&*platform)), frames)
        }
    }

    impl Platform for Frames {
        fn lock_supported(&self) -> bool {
            false
        }
        fn lock_session(&self) -> Result<(), String> {
            Err("a fake".into())
        }
        fn unlock_session(&self) {}
        fn watch_lock(&self, _report: Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>) {}
        fn watch_lock_screen(&self, _report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>) {
        }
        fn watch_lock_activity(&self, _report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {}
        fn watchdog_while_locked(&self) {}
        fn set_lock_window_kind(&self, _present: bool) {}
        fn request(&self, _line: &str) -> Result<(), String> {
            Ok(())
        }
        fn after_presented(&self, global: &'static str, done: Done) {
            assert_eq!(global, "Sketch");
            *self.asked.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            if self.presents {
                done(Presented::Presented);
            } else {
                self.held
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push_back(done);
            }
        }
        fn after_answers_drawn(&self, global: &'static str, done: Done) {
            if self.draws {
                *self.asked.lock().unwrap_or_else(PoisonError::into_inner) += 1;
                done(Presented::Presented);
            } else {
                self.after_presented(global, done);
            }
        }
        fn quit(&self) {}
        fn runtime_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    fn ask() -> Tiles {
        ask_on("desktop")
    }

    fn ask_on(canvas: &str) -> Tiles {
        Tiles {
            canvas: canvas.to_owned(),
            x: Length(0.0),
            y: Length(0.0),
            width: Length(960.0),
            height: Length(480.0),
            scale: 2.0,
        }
    }

    fn event(kind: PointerEventKind, x: f64, y: f64) -> PointerEvent {
        PointerEvent {
            kind,
            button: PointerEventButton::Left,
            x: Length(x),
            y: Length(y),
            modifiers: KeyboardModifiers::default(),
        }
    }

    fn running(presents: bool) -> (Running<Sketch>, Arc<Frames>) {
        running_on(Frames::ui(presents))
    }

    fn running_on((ui, frames): (Ui, Arc<Frames>)) -> (Running<Sketch>, Arc<Frames>) {
        let running = Running::<Sketch>::start(SketchConfig::new(Options::default(), ui));
        running.mailbox.demand(Demand::default().query(ask()));
        (running, frames)
    }

    fn tiles_of(state: &Snapshot, running: &Running<Sketch>) -> Vec<SketchTile> {
        let _ = state;
        running
            .snapshot
            .borrow()
            .answer_of(&ask())
            .cloned()
            .unwrap_or_default()
    }

    fn stroke(running: &Running<Sketch>) {
        running
            .mailbox
            .act(event(PointerEventKind::Down, 20.0, 20.0));
        for step in 1..=20 {
            running.mailbox.act(PointerEvent {
                button: PointerEventButton::Other,
                ..event(PointerEventKind::Move, 20.0 + f64::from(step) * 10.0, 20.0)
            });
        }
        running
            .mailbox
            .act(event(PointerEventKind::Up, 220.0, 20.0));
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Sketch::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn work_follows_the_asks_and_nothing_else() {
        let sketch = |needs: &Needs<Sketch>| {
            let model = Model::new(Options::default());
            let (ui, _) = Frames::ui(true);
            Sketch {
                model,
                config: SketchConfig::new(Options::default(), ui.clone()),
                seen: 0,
                ui,
                asks: Vec::new(),
                tiles: HashMap::new(),
                running: false,
                gating: false,
                spare: Vec::new(),
            }
            .work(needs)
            .described()
        };
        assert!(
            sketch(&Needs::default()).is_empty(),
            "nothing runs while no window asks"
        );
        assert_eq!(sketch(&Needs::default().query(ask())).len(), 1);
    }

    #[tokio::test]
    async fn a_stroke_is_answered_as_tiles_with_the_pen_colour_and_undo_clears_them() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                stroke(&running);
                let state = until(&mut running.snapshot, |state| {
                    !state.annotated.is_empty()
                        && state
                            .answer_of(&ask())
                            .is_some_and(|tiles| !tiles.is_empty())
                })
                .await;
                running.settled().await;
                let tiles = tiles_of(&state, &running);
                let first = tiles.first().expect("a tile");
                assert_eq!(
                    (first.x.0, first.y.0, first.width.0, first.height.0),
                    (0.0, 0.0, 240.0, 240.0)
                );
                let pixels = first.image.0.clone().expect("pixels");
                assert_eq!((pixels.width(), pixels.height()), (480, 480), "scale 2");
                // the middle of the stroke at (100, 20): the default colour, opaque
                let at = ((40 * 480 + 200) * 4) as usize;
                assert_eq!(pixels.rgba().get(at + 3), Some(&255));
                assert!(pixels.rgba().get(at).is_some_and(|red| *red > 150));
                running.mailbox.act(Undo);
                until(&mut running.snapshot, |state| {
                    state.annotated.is_empty() && state.answer_of(&ask()).is_some_and(Vec::is_empty)
                })
                .await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_pen_stroke_is_in_the_tiles_before_the_release() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                running.mailbox.quiet().await;
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 20.0, 20.0));
                // the press's job has ended and the gate is open: only the moves are left to draw
                running.mailbox.quiet().await;
                for step in 1..=20 {
                    running.mailbox.act(PointerEvent {
                        button: PointerEventButton::Other,
                        ..event(PointerEventKind::Move, 20.0 + f64::from(step) * 10.0, 20.0)
                    });
                }
                // (60, 20) at scale 2: on the stroke, which trails the pointer, and off the press's dot
                let at = ((40 * 480 + 120) * 4 + 3) as usize;
                until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&ask())
                        .and_then(|tiles| tiles.first())
                        .and_then(|tile| tile.image.0.as_ref())
                        .is_some_and(|pixels| pixels.rgba().get(at) == Some(&255))
                })
                .await;
                running.shutdown().await;
            })
            .await;
    }

    fn key(running: &Running<Sketch>, text: &str) {
        running.mailbox.act(KeyEvent {
            text: text.to_owned(),
            modifiers: KeyboardModifiers::default(),
        });
    }

    #[tokio::test]
    async fn a_typed_text_is_in_the_tiles_while_typed_and_after_the_enter() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                running.mailbox.act(SetTool { tool: Tool::Text });
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 40.0, 40.0));
                running.mailbox.act(event(PointerEventKind::Up, 40.0, 40.0));
                for letter in ["H", "H", "H"] {
                    key(&running, letter);
                }
                let typing = until(&mut running.snapshot, |state| {
                    state.editing_text
                        && state.caret.area() > 0.0
                        && state
                            .answer_of(&ask())
                            .is_some_and(|tiles| !tiles.is_empty())
                })
                .await;
                assert!(
                    typing.annotated.is_empty(),
                    "the text isn't in the document until it ends"
                );
                key(&running, "\n");
                let done = until(&mut running.snapshot, |state| {
                    !state.annotated.is_empty() && !state.editing_text
                })
                .await;
                assert!(done.caret.area() < f64::EPSILON);
                running.settled().await;
                running.mailbox.act(Undo);
                until(&mut running.snapshot, |state| state.annotated.is_empty()).await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn an_unchanged_tile_keeps_its_pixels_when_another_changes() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                stroke(&running);
                until(&mut running.snapshot, |state| !state.annotated.is_empty()).await;
                running.settled().await;
                let before = running
                    .snapshot
                    .borrow()
                    .answer_of(&ask())
                    .cloned()
                    .unwrap_or_default();
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 700.0, 400.0));
                running
                    .mailbox
                    .act(event(PointerEventKind::Up, 700.0, 400.0));
                let after = until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&ask())
                        .is_some_and(|tiles| tiles.len() > before.len())
                })
                .await
                .answer_of(&ask())
                .cloned()
                .unwrap_or_default();
                for tile in &before {
                    assert!(
                        after.iter().any(|other| other == tile),
                        "the tile at {} is the same",
                        tile.x.0
                    );
                }
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_press_and_its_release_during_a_stalled_job_are_not_dropped() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(false);
                // 1000 moves arrive behind a job that waits for a frame that never presents
                running.mailbox.act(event(PointerEventKind::Down, 5.0, 5.0));
                for step in 0..1000 {
                    if step % 50 == 0 {
                        tokio::task::yield_now().await;
                    }
                    running.mailbox.act(PointerEvent {
                        button: PointerEventButton::Other,
                        ..event(
                            PointerEventKind::Move,
                            5.0 + f64::from(step) * 0.5,
                            5.0 + f64::from(step % 90),
                        )
                    });
                }
                running
                    .mailbox
                    .act(event(PointerEventKind::Up, 400.0, 100.0));
                until(&mut running.snapshot, |state| !state.annotated.is_empty()).await;
                running.settled().await;
                running.mailbox.act(Undo);
                until(&mut running.snapshot, |state| state.annotated.is_empty()).await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_job_never_waits_beyond_the_fallback_for_a_frame_that_never_comes() {
        LocalSet::new()
            .run_until(async {
                let (mut running, frames) = running(false);
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 20.0, 20.0));
                until(&mut running.snapshot, |_| {
                    !frames
                        .held
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_empty()
                })
                .await;
                running.settled().await;
                let before = running.snapshot.borrow().answer_of(&ask()).cloned();
                running.mailbox.act(PointerEvent {
                    button: PointerEventButton::Other,
                    ..event(PointerEventKind::Move, 300.0, 300.0)
                });
                let started = tokio::time::Instant::now();
                until(&mut running.snapshot, |state| {
                    state.answer_of(&ask()).cloned() != before
                })
                .await;
                assert!(
                    started.elapsed() <= GATE + Duration::from_millis(5),
                    "{:?}",
                    started.elapsed()
                );
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_presented_frame_opens_the_gate_before_the_fallback() {
        the_gate_opens_before_the_fallback(Frames::ui(true)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_committed_frame_opens_the_gate_before_it_is_presented() {
        the_gate_opens_before_the_fallback(Frames::drawing()).await;
    }

    async fn the_gate_opens_before_the_fallback(frames: (Ui, Arc<Frames>)) {
        LocalSet::new()
            .run_until(async {
                let (mut running, frames) = running_on(frames);
                running.mailbox.act(SetTool {
                    tool: Tool::Rectangle,
                });
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 20.0, 20.0));
                running.mailbox.quiet().await;
                let started = tokio::time::Instant::now();
                // the first move's job starts at once, the second move's after the gate
                for (x, y) in [(100.0, 100.0), (600.0, 300.0)] {
                    running.mailbox.act(PointerEvent {
                        button: PointerEventButton::Other,
                        ..event(PointerEventKind::Move, x, y)
                    });
                }
                until(&mut running.snapshot, |state| {
                    state.answer_of(&ask()).is_some_and(|tiles| {
                        tiles
                            .iter()
                            .any(|tile| tile.x.0 >= 480.0 && tile.y.0 >= 240.0)
                    })
                })
                .await;
                assert!(started.elapsed() < GATE, "{:?}", started.elapsed());
                assert!(*frames.asked.lock().unwrap_or_else(PoisonError::into_inner) >= 1);
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn the_tiles_go_with_the_ask_and_the_document_stays() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                stroke(&running);
                until(&mut running.snapshot, |state| !state.annotated.is_empty()).await;
                running.settled().await;
                running.mailbox.demand(Demand::default());
                until(&mut running.snapshot, |state| {
                    state.answer_of(&ask()).is_none()
                })
                .await;
                running.mailbox.demand(Demand::default().query(ask()));
                until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&ask())
                        .is_some_and(|tiles| !tiles.is_empty())
                })
                .await;
                assert_eq!(running.snapshot.borrow().annotated, ["desktop"]);
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn clear_answers_an_empty_list_and_a_hostile_ask_answers_one_too() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                let hostile = Tiles {
                    canvas: "desktop".to_owned(),
                    x: Length(f64::NAN),
                    y: Length(0.0),
                    width: Length(-5.0),
                    height: Length(1.0e12),
                    scale: f32::INFINITY,
                };
                running
                    .mailbox
                    .demand(Demand::default().query(ask()).query(hostile.clone()));
                stroke(&running);
                until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&ask())
                        .is_some_and(|tiles| !tiles.is_empty())
                })
                .await;
                assert!(
                    running
                        .snapshot
                        .borrow()
                        .answer_of(&hostile)
                        .is_none_or(Vec::is_empty)
                );
                running.mailbox.act(Clear {
                    canvas: "desktop".to_owned(),
                });
                until(&mut running.snapshot, |state| {
                    state.annotated.is_empty() && state.answer_of(&ask()).is_some_and(Vec::is_empty)
                })
                .await;
                running.shutdown().await;
            })
            .await;
    }

    fn on(canvas: &str) -> SetCanvas {
        SetCanvas {
            canvas: canvas.to_owned(),
        }
    }

    fn answered(running: &Running<Sketch>, canvas: &str) -> Vec<SketchTile> {
        running
            .snapshot
            .borrow()
            .answer_of(&ask_on(canvas))
            .cloned()
            .unwrap_or_default()
    }

    fn annotated(running: &Running<Sketch>, canvas: &str) -> bool {
        let state = running.snapshot.borrow().clone();
        Annotated {
            canvas: canvas.to_owned(),
        }
        .answer_over(&state, &())
    }

    /// A running service whose windows ask for `desktop`, `b` and the `more` canvases, with a
    /// stroke on `desktop` and on `b`, and `desktop` edited.
    async fn two_drawn(more: &[&str]) -> (Running<Sketch>, Arc<Frames>) {
        let (ui, frames) = Frames::ui(true);
        let mut running = Running::<Sketch>::start(SketchConfig::new(Options::default(), ui));
        let mut demand = Demand::default().query(ask()).query(ask_on("b"));
        for canvas in more {
            demand = demand.query(ask_on(canvas));
        }
        running.mailbox.demand(demand);
        stroke(&running);
        until(&mut running.snapshot, |state| {
            state.annotated == ["desktop"]
                && state
                    .answer_of(&ask())
                    .is_some_and(|tiles| !tiles.is_empty())
        })
        .await;
        running.mailbox.quiet().await;
        running.mailbox.act(on("b"));
        stroke(&running);
        until(&mut running.snapshot, |state| {
            state.annotated == ["b", "desktop"]
                && state
                    .answer_of(&ask_on("b"))
                    .is_some_and(|tiles| !tiles.is_empty())
        })
        .await;
        running.mailbox.act(on("desktop"));
        running.mailbox.quiet().await;
        (running, frames)
    }

    #[tokio::test]
    async fn a_stroke_across_two_outputs_reaches_the_tiles_of_both() {
        LocalSet::new()
            .run_until(async {
                let right = Tiles {
                    x: Length(960.0),
                    ..ask()
                };
                let (mut running, _) = running(true);
                running
                    .mailbox
                    .demand(Demand::default().query(ask()).query(right.clone()));
                running.mailbox.quiet().await;
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 900.0, 100.0));
                for step in 1..=12 {
                    running.mailbox.act(PointerEvent {
                        button: PointerEventButton::Other,
                        ..event(
                            PointerEventKind::Move,
                            900.0 + f64::from(step) * 10.0,
                            100.0,
                        )
                    });
                }
                running
                    .mailbox
                    .act(event(PointerEventKind::Up, 1020.0, 100.0));
                until(&mut running.snapshot, |state| {
                    [ask(), right.clone()].iter().all(|asked| {
                        state
                            .answer_of(asked)
                            .is_some_and(|tiles| !tiles.is_empty())
                    })
                })
                .await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn edits_on_one_canvas_leave_the_tiles_of_another_unchanged() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = two_drawn(&[]).await;
                let before_b = answered(&running, "b");
                let before_a = answered(&running, "desktop");
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 700.0, 400.0));
                running
                    .mailbox
                    .act(event(PointerEventKind::Up, 700.0, 400.0));
                until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&ask())
                        .is_some_and(|tiles| tiles.len() > before_a.len())
                })
                .await;
                running.mailbox.quiet().await;
                assert_eq!(answered(&running, "b"), before_b);
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_clear_of_another_canvas_empties_its_tiles_while_one_is_edited() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = two_drawn(&[]).await;
                let before_a = answered(&running, "desktop");
                running.mailbox.act(Clear {
                    canvas: "b".to_owned(),
                });
                until(&mut running.snapshot, |state| {
                    state.answer_of(&ask_on("b")).is_some_and(Vec::is_empty)
                })
                .await;
                assert!(!annotated(&running, "b"));
                assert!(annotated(&running, "desktop"));
                assert_eq!(answered(&running, "desktop"), before_a);
                running.mailbox.act(on("b"));
                running.mailbox.act(Undo);
                until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&ask_on("b"))
                        .is_some_and(|tiles| !tiles.is_empty())
                })
                .await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_discard_empties_the_canvas_edited_or_not_and_its_history_goes() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = two_drawn(&[]).await;
                running.mailbox.act(Discard {
                    canvas: "b".to_owned(),
                });
                until(&mut running.snapshot, |state| {
                    state.answer_of(&ask_on("b")).is_some_and(Vec::is_empty)
                })
                .await;
                assert!(!annotated(&running, "b"));
                assert!(annotated(&running, "desktop"));
                running.mailbox.act(Discard {
                    canvas: "desktop".to_owned(),
                });
                until(&mut running.snapshot, |state| {
                    state.answer_of(&ask()).is_some_and(Vec::is_empty)
                })
                .await;
                assert!(!annotated(&running, "desktop"));
                assert_eq!(running.snapshot.borrow().canvas, "desktop");
                running.mailbox.act(Undo);
                running.mailbox.act(on("b"));
                running.mailbox.act(Undo);
                running.mailbox.quiet().await;
                assert!(!annotated(&running, "desktop") && !annotated(&running, "b"));
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn an_unknown_canvas_answers_empty_and_is_not_created() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = two_drawn(&["never"]).await;
                until(&mut running.snapshot, |state| {
                    state.answer_of(&ask_on("never")).is_some_and(Vec::is_empty)
                })
                .await;
                running.mailbox.act(Clear {
                    canvas: "never".to_owned(),
                });
                running.mailbox.act(Discard {
                    canvas: "never".to_owned(),
                });
                running.mailbox.quiet().await;
                assert!(!annotated(&running, "never"));
                assert_eq!(running.snapshot.borrow().annotated, ["b", "desktop"]);
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_stroke_in_progress_is_dropped_by_set_canvas_and_lands_on_neither() {
        LocalSet::new()
            .run_until(async {
                let (ui, _) = Frames::ui(true);
                let mut running =
                    Running::<Sketch>::start(SketchConfig::new(Options::default(), ui));
                running
                    .mailbox
                    .demand(Demand::default().query(ask()).query(ask_on("b")));
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 20.0, 20.0));
                running.mailbox.act(PointerEvent {
                    button: PointerEventButton::Other,
                    ..event(PointerEventKind::Move, 200.0, 20.0)
                });
                running.mailbox.act(on("b"));
                running
                    .mailbox
                    .act(event(PointerEventKind::Up, 220.0, 20.0));
                until(&mut running.snapshot, |state| state.canvas == "b").await;
                running.mailbox.quiet().await;
                assert_eq!(running.snapshot.borrow().annotated, [] as [&str; 0]);
                assert_eq!(answered(&running, "b"), []);
                assert_eq!(answered(&running, "desktop"), []);
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn select_all_shows_the_selection_and_delete_selection_takes_it_away() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                running.mailbox.act(SetTool {
                    tool: Tool::Rectangle,
                });
                until(&mut running.snapshot, |state| state.tool == Tool::Rectangle).await;
                running
                    .mailbox
                    .act(event(PointerEventKind::Down, 20.0, 20.0));
                running
                    .mailbox
                    .act(event(PointerEventKind::Up, 120.0, 80.0));
                until(&mut running.snapshot, |state| !state.annotated.is_empty()).await;
                running.mailbox.act(SelectAll);
                let state = until(&mut running.snapshot, |state| state.selection.visible).await;
                assert_eq!(state.tool, Tool::Select);
                let rect = state.selection.rect;
                assert!(rect.x0 < 20.0 && rect.x1 > 120.0 && rect.y0 < 20.0 && rect.y1 > 80.0);
                running.mailbox.act(DeleteSelection);
                until(&mut running.snapshot, |state| {
                    state.annotated.is_empty() && !state.selection.visible
                })
                .await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn options_set_while_it_runs_reach_the_next_session() {
        LocalSet::new()
            .run_until(async {
                let (ui, _) = Frames::ui(true);
                let config = SketchConfig::new(Options::default(), ui);
                let mut running = Running::<Sketch>::start(config.clone());
                running.mailbox.act(SetActive { active: true });
                until(&mut running.snapshot, |state| state.active).await;
                assert_eq!(running.snapshot.borrow().tool, Tool::Pen);
                config.set_options(Options {
                    default_tool: Tool::Arrow,
                    remember_last_tool: false,
                    ..Options::default()
                });
                running.mailbox.act(SetActive { active: false });
                until(&mut running.snapshot, |state| !state.active).await;
                running.mailbox.act(SetActive { active: true });
                until(&mut running.snapshot, |state| {
                    state.active && state.tool == Tool::Arrow
                })
                .await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn an_escape_with_nothing_to_drop_is_an_event_and_a_scroll_reports_the_property() {
        LocalSet::new()
            .run_until(async {
                let (mut running, _) = running(true);
                running.mailbox.act(Cancel);
                let _nothing: NothingToCancel = running.event().await;
                running.mailbox.act(ScrollEvent {
                    delta: Length(-60.0),
                    source: PointerScrollSource::Wheel,
                    stopped: false,
                    modifiers: KeyboardModifiers::default(),
                });
                let adjusted: Adjusted = running.event().await;
                assert_eq!(
                    (adjusted.property, adjusted.value, adjusted.default),
                    (Property::Size, 6.0, false)
                );
                running.shutdown().await;
            })
            .await;
    }
}
