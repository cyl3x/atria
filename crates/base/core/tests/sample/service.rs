//! The sample service that uses every part of a definition, shared by core's tests and the
//! runtime's: a rate-driven property, a keyed list, an action that coalesces, one that activates,
//! one only the runtime sends, a view whose context caches its pictures, a function the UI thread
//! answers and one it answers from the latest state, a query with a list answer, an activity with
//! joins, a server placed in `Logic` windows, an event with an enum argument, one that answers the
//! window that called, and a second global over the same actor.

use std::cell::Cell;
use std::convert::Infallible;
use std::future::{Future, ready};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_core::actor::{Attempt, Ctx, Done, Failure, Needs, Service, Surface, Work};
use atria_core::definition::{
    Action, Activity, Color, Context, Event, FailureReason, Function, FunctionOver,
    KeyboardModifiers, Length, MouseCursor, PointerEventButton, PointerEventKind, Progress,
    Project, PropertyId, Query, Shape, Shared, View,
};
use atria_core::{Cached, Image, ImageCache, Pixels, UnavailableReason};

/// How loud an item is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Shape)]
#[shape(name = "SampleLevel")]
pub(crate) enum Level {
    /// Not at all.
    #[default]
    Quiet,
    /// As loud as it goes.
    Loud,
    /// Off: the item has no power.
    PowerOff,
}

/// Why a call of the sample service failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Shape, FailureReason)]
pub(crate) enum SampleFailureReason {
    /// It didn't work.
    #[default]
    Failed,
    /// The service isn't there.
    Unavailable,
    /// The item isn't there.
    NotFound,
    /// Not allowed.
    NotAllowed,
    /// It took too long.
    TimedOut,
    /// The arguments are no good.
    Invalid,
    /// The sample's own reason.
    Stuck,
}

/// One item.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "SampleItem")]
pub(crate) struct Item {
    /// Its id, stable while it exists.
    pub(crate) id: String,
    /// Its name.
    pub(crate) name: String,
    /// How loud it is.
    pub(crate) level: Level,
    /// Its battery's charge, 0 to 1, when it has one.
    pub(crate) charge: Option<f64>,
}

/// What the backend is busy with.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "SampleLoad")]
pub(crate) struct Load {
    /// All of it, 0 to 1.
    pub(crate) total: f64,
    /// Each core's, 0 to 1.
    pub(crate) cores: Vec<f64>,
}

/// A sample service: items with a level, and the backend's load.
#[derive(Debug, Default, PartialEq, View)]
#[view(global = "Sample", availability, context = SampleImages)]
pub(crate) struct SampleView {
    /// The backend's load.
    #[view(rate = "2s")]
    pub(crate) load: Option<Load>,
    /// Every item, by id.
    #[view(key = id, long, watched)]
    pub(crate) items: Vec<Item>,
    /// The names of the loud items.
    #[view(watched)]
    pub(crate) loud: Vec<String>,
    /// The level new items start at.
    pub(crate) level: Level,
    /// The backend's badge; empty without one.
    pub(crate) badge: Image,
    /// The colour of the last mark.
    pub(crate) ink: Color,
    /// The cursor of the last mark.
    pub(crate) cursor: MouseCursor,
}

/// What the sample's view shares on the UI thread: the pictures of its badges, made once while
/// the same pixels come.
#[derive(Debug)]
pub(crate) struct SampleImages {
    pub(crate) badges: ImageCache<&'static str>,
}

impl Default for SampleImages {
    fn default() -> Self {
        Self {
            badges: ImageCache::new("sample badges"),
        }
    }
}

impl Context for SampleImages {
    fn caches(&self, each: &mut dyn FnMut(&dyn Cached)) {
        each(&self.badges);
    }
}

/// What the service publishes.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SampleState {
    /// The backend's load, once sampled.
    pub(crate) load: Option<Load>,
    /// Every item.
    pub(crate) items: Vec<Item>,
    /// The level new items start at.
    pub(crate) level: Level,
    /// The backend's badge, decoded.
    pub(crate) badge: Option<Pixels>,
    /// The colour of the last mark.
    pub(crate) ink: Color,
    /// The cursor of the last mark.
    pub(crate) cursor: MouseCursor,
}

impl Project<SampleState> for SampleView {
    fn project(state: &SampleState, images: &SampleImages) -> Self {
        Self {
            load: state.load.clone(),
            items: state.items.clone(),
            loud: state
                .items
                .iter()
                .filter(|item| item.level == Level::Loud)
                .map(|item| item.name.clone())
                .collect(),
            level: state.level,
            badge: Image(
                state
                    .badge
                    .as_ref()
                    .map(|pixels| images.badges.picture("badge", pixels)),
            ),
            ink: state.ink,
            cursor: state.cursor,
        }
    }

    /// A powered-off item stands in for a compositor that lacks the protocol.
    fn unavailable(state: &SampleState) -> Option<UnavailableReason> {
        state
            .items
            .iter()
            .any(|item| item.level == Level::PowerOff)
            .then_some(UnavailableReason::NotSupported)
    }

    /// The first loud item's name, as a stand-in for a compositor's focused output.
    fn focused_output(state: &SampleState) -> Option<String> {
        state
            .items
            .iter()
            .find(|item| item.level == Level::Loud)
            .map(|item| item.name.clone())
    }
}

/// Sets how loud an item is. A newer one for the same item replaces one that waits.
#[derive(Debug, Action)]
#[action(setter, attempt, target = id)]
pub(crate) struct SetLevel {
    /// The item.
    pub(crate) id: String,
    /// Its new level.
    pub(crate) level: Level,
}

/// Makes an item loud, reporting on `set-level`'s attempt as a call of it does.
#[derive(Debug, Action)]
#[action(command, reports = SetLevel)]
pub(crate) struct Louden {
    /// The item.
    pub(crate) id: String,
}

/// Ends the calls `set-level` kept open: the runtime or IPC sends it, a config can't.
#[derive(Debug, Action)]
#[action(command)]
pub(crate) struct Release;

/// Reads every item again.
#[derive(Debug, Action)]
#[action(command)]
pub(crate) struct Rescan;

/// Reconnects to the backend: the runtime or IPC sends it, a config can't.
#[derive(Debug, Action)]
#[action(command)]
pub(crate) struct Reconnect;

/// Makes new items start loud or quiet.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub(crate) struct SetLoud {
    /// Whether they start loud.
    pub(crate) loud: bool,
}

/// Opens an item in its application, which the compositor lets take the focus.
#[derive(Debug, Action)]
#[action(command, activates)]
pub(crate) struct Open {
    /// The item.
    pub(crate) id: String,
    /// The activation token the window got.
    #[action(token)]
    pub(crate) token: Option<String>,
}

/// Pokes at a point of the calling window.
#[derive(Debug, Action)]
#[action(command, window_point)]
pub(crate) struct Poke {
    /// The point's place in the window, horizontally.
    pub(crate) x: Length,
    /// The point's place in the window, vertically.
    pub(crate) y: Length,
}

/// A pointer event with a colour and a cursor, which the service shows back.
#[derive(Debug, Clone, Copy, PartialEq, Action)]
#[action(command)]
pub(crate) struct Mark {
    /// What happened.
    pub(crate) kind: PointerEventKind,
    /// The button.
    pub(crate) button: PointerEventButton,
    /// The keys held.
    pub(crate) modifiers: KeyboardModifiers,
    /// The colour shown.
    pub(crate) ink: Color,
    /// The cursor shown.
    pub(crate) cursor: MouseCursor,
}

/// The items whose names contain `text`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<Item>, attempt)]
pub(crate) struct Lookup {
    /// What the names contain.
    pub(crate) text: String,
}

/// The name of `level`, in English.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub(crate) struct LevelName {
    /// The level.
    pub(crate) level: Level,
}

/// What the sample's functions share on the UI thread: how often they were asked.
#[derive(Debug, Default)]
pub(crate) struct Names {
    asked: Cell<u32>,
}

impl Context for Names {}

impl Function<Names> for LevelName {
    fn answer(&self, names: &Names) -> String {
        names.asked.update(|n| n + 1);
        match self.level {
            Level::Quiet => "quiet",
            Level::Loud => "loud",
            Level::PowerOff => "off",
        }
        .to_owned()
    }
}

/// A global with no property: only a function over the state, which has to be shown the state
/// all the same.
#[derive(Debug, Default, PartialEq, View)]
#[view(global = "Tally")]
pub(crate) struct TallyView {}

impl Project<SampleState> for TallyView {
    fn project(_state: &SampleState, (): &()) -> Self {
        Self {}
    }
}

/// How many items are loud and have a name that starts with `prefix`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = i32)]
pub(crate) struct LoudCount {
    /// What the name starts with; every name when empty.
    pub(crate) prefix: String,
}

impl FunctionOver<SampleState> for LoudCount {
    fn answer_over(&self, state: &SampleState, (): &()) -> i32 {
        let count = state
            .items
            .iter()
            .filter(|item| item.level == Level::Loud && item.name.starts_with(&self.prefix))
            .count();
        i32::try_from(count).unwrap_or(i32::MAX)
    }
}

/// The names of the items that start with `prefix`; reads no view property.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<String>)]
pub(crate) struct NamesFrom {
    /// What the names start with.
    pub(crate) prefix: String,
}

impl FunctionOver<SampleState> for NamesFrom {
    fn answer_over(&self, state: &SampleState, (): &()) -> Vec<String> {
        state
            .items
            .iter()
            .filter(|item| item.name.starts_with(&self.prefix))
            .map(|item| item.name.clone())
            .collect()
    }
}

/// How an item's name is shown in a window.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub(crate) struct Magnified {
    /// The item's id.
    pub(crate) id: String,
    /// The scale of the window that asks.
    #[query(window_scale)]
    pub(crate) window_scale: f32,
}

/// The items shown whose names contain `text`. Its attempt is `busy` while no item is shown, and
/// `failed` when none matches.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<Item>, attempt)]
pub(crate) struct Search {
    /// What the names contain.
    pub(crate) text: String,
}

impl FunctionOver<SampleState, (), SampleFailureReason> for Search {
    const READS: &'static [PropertyId] = &[SampleView::ITEMS];

    fn answer_over(&self, state: &SampleState, (): &()) -> Vec<Item> {
        state
            .items
            .iter()
            .filter(|item| item.name.contains(&self.text))
            .cloned()
            .collect()
    }

    fn attempt_over(&self, state: &SampleState, (): &()) -> Progress<SampleFailureReason> {
        if state.items.is_empty() {
            Progress::Busy
        } else if state
            .items
            .iter()
            .any(|item| item.name.contains(&self.text))
        {
            Progress::Done
        } else {
            Progress::Failed(Failure::shared(Shared::NotFound, "no item matches"))
        }
    }
}

/// Keeps the items' levels sampled while it exists.
#[derive(Debug, Clone, PartialEq, Activity)]
pub(crate) struct SampleHold {
    /// How long a changed level stays marked.
    #[join(max)]
    pub(crate) linger: Duration,
    /// The items to sample, all of them while empty.
    #[join(union)]
    pub(crate) items: Vec<String>,
    /// Whether the loud items are sampled too.
    #[join(any)]
    pub(crate) loud: bool,
    /// How many items are sampled at most.
    #[join(min)]
    pub(crate) limit: i32,
}

impl Default for SampleHold {
    fn default() -> Self {
        Self {
            linger: Duration::ZERO,
            items: Vec::new(),
            loud: false,
            limit: 50,
        }
    }
}

/// Makes the shell the items' server while it exists.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub(crate) struct SampleServer;

/// An item's level changed.
#[derive(Debug, Event)]
pub(crate) struct LevelChanged {
    /// The item.
    pub(crate) id: String,
    /// Its new level.
    pub(crate) level: Level,
}

/// An item was opened: the window that asked hears it.
#[derive(Debug, Event)]
#[event(reply)]
pub(crate) struct Opened {
    /// The item.
    pub(crate) id: String,
}

/// The backend, a fake: what the service wrote to it.
#[derive(Debug, Default)]
pub(crate) struct Backend {
    levels: Mutex<Vec<(String, Level)>>,
    opened: Mutex<Vec<(String, Option<String>)>>,
    poked: Mutex<Vec<(f64, f64)>>,
    marked: Mutex<Vec<Mark>>,
    /// The calls without arguments, as a real backend would take them.
    calls: Mutex<Vec<&'static str>>,
    /// Whether `set-level` keeps its call open until [`Release`].
    holding: AtomicBool,
    /// The lookups answered, which a level change answers again.
    lookups: Mutex<Vec<Lookup>>,
    /// The calls kept open.
    parked: Mutex<Vec<Attempt<SampleFailureReason>>>,
}

impl Backend {
    /// Makes `set-level` keep its call open until a `Release`, as a slow backend does.
    pub(crate) fn hold(&self, holding: bool) {
        self.holding.store(holding, Ordering::SeqCst);
    }

    /// The levels the service set, in order.
    pub(crate) fn levels(&self) -> Vec<(String, Level)> {
        self.levels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The items the service opened, with their activation tokens, in order.
    pub(crate) fn opened(&self) -> Vec<(String, Option<String>)> {
        self.opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The points the service was poked at, in order.
    pub(crate) fn poked(&self) -> Vec<(f64, f64)> {
        self.poked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The marks the service was given, in order.
    pub(crate) fn marked(&self) -> Vec<Mark> {
        self.marked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The calls without arguments the service made, in order.
    pub(crate) fn calls(&self) -> Vec<&'static str> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn call(&self, call: &'static str) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }
}

// a second global over the same state; it declares no type of `Sample`'s, as each global
// declares its own
/// The level new items start at, as a switch.
#[derive(Debug, Default, PartialEq, View)]
#[view(global = "Levels", needed_with = "LockWindow")]
pub(crate) struct LevelsView {
    /// Whether new items start loud.
    #[view(watched)]
    pub(crate) loud: bool,
}

impl Project<SampleState> for LevelsView {
    fn project(state: &SampleState, (): &()) -> Self {
        Self {
            loud: state.level == Level::Loud,
        }
    }
}

/// The sample service. Its state lives in its context, which it changes in place.
#[derive(Debug)]
pub(crate) struct Sample {
    /// What it writes to.
    pub(crate) backend: Arc<Backend>,
}

impl Service for Sample {
    const NAME: &'static str = "sample";
    const WAIT: Duration = Duration::from_millis(1500);
    type Config = Arc<Backend>;
    type State = SampleState;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<SampleView>()
            .failure::<SampleFailureReason>()
            .action(Self::set_level)
            .action(Self::louden)
            .action(Self::rescan)
            .action(Self::open)
            .action(Self::poke)
            .action(Self::mark)
            .function::<LevelName, _>()
            .function::<Search, _>()
            .query::<Lookup>()
            .query::<Magnified>()
            .activity::<SampleHold>()
            .activity::<SampleServer>()
            .event::<LevelChanged>()
            .event::<Opened>();
        surface.global::<LevelsView>().action(Self::set_loud);
        surface
            .global::<TallyView>()
            .function::<LoudCount, _>()
            .function::<NamesFrom, _>();
        surface.internal(Self::release).internal(Self::reconnect);
    }

    fn start(
        backend: &Arc<Backend>,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Infallible>> {
        ctx.publish(SampleState {
            load: None,
            items: vec![item("a", "Alpha"), item("b", "Beta")],
            level: Level::Quiet,
            badge: None,
            ..SampleState::default()
        });
        ready(Ok(Self {
            backend: Arc::clone(backend),
        }))
    }

    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        if let Some(rate) = needs.rate(SampleView::LOAD) {
            work.every("load", rate, Self::sample);
        }
        if let Some(hold) = needs.placed::<SampleHold>() {
            work.every_with(
                "hold",
                hold.linger.max(Duration::from_secs(1)),
                hold.clone(),
                Self::hold,
            );
        }
        if needs.placed::<SampleServer>().is_some() {
            work.hold("server", Self::serve, Self::unserve);
        }
        for lookup in needs.queries::<Lookup>() {
            work.hold_for("lookup", lookup.clone(), Self::look_up, Self::forget);
        }
        work
    }
}

impl Sample {
    pub(crate) fn set_level(
        &mut self,
        SetLevel { id, level }: SetLevel,
        ctx: &mut Ctx<Self>,
    ) -> Done<SampleFailureReason> {
        self.backend
            .levels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((id.clone(), level));
        let mut changed = false;
        ctx.update(|state| {
            if let Some(item) = state.items.iter_mut().find(|item| item.id == id) {
                changed = item.level != level;
                item.level = level;
            }
        });
        if changed {
            ctx.emit(LevelChanged { id, level });
            let lookups = self
                .backend
                .lookups
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            for lookup in &lookups {
                self.look_up(lookup, ctx);
            }
        }
        if self.backend.holding.load(Ordering::SeqCst) {
            let pending = ctx.attempt();
            self.backend
                .parked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(pending);
        }
        Ok(())
    }

    pub(crate) fn louden(
        &mut self,
        Louden { id }: Louden,
        ctx: &mut Ctx<Self>,
    ) -> Done<SampleFailureReason> {
        self.set_level(
            SetLevel {
                id,
                level: Level::Loud,
            },
            ctx,
        )
    }

    /// Reads the items a placed `SampleHold` names from the demand, which no hook copies.
    fn rescan(&mut self, _: Rescan, ctx: &mut Ctx<Self>) {
        let held = ctx
            .needs()
            .placed::<SampleHold>()
            .is_some_and(|hold| !hold.items.is_empty());
        self.backend
            .call(if held { "rescan the held" } else { "rescan" });
    }

    fn set_loud(&mut self, SetLoud { loud }: SetLoud, ctx: &mut Ctx<Self>) {
        self.backend.call("set loud");
        ctx.update(|state| state.level = if loud { Level::Loud } else { Level::Quiet });
    }

    fn release(&mut self, _: Release, _ctx: &mut Ctx<Self>) {
        let parked = std::mem::take(
            &mut *self
                .backend
                .parked
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for pending in parked {
            pending.done();
        }
    }

    fn reconnect(&mut self, _: Reconnect) {
        self.backend.call("reconnect");
    }

    pub(crate) fn open(&mut self, Open { id, token }: Open, ctx: &mut Ctx<Self>) {
        self.backend
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((id.clone(), token));
        ctx.emit(Opened { id });
    }

    pub(crate) fn poke(&mut self, Poke { x, y }: Poke) {
        self.backend
            .poked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((x.0, y.0));
    }

    pub(crate) fn mark(&mut self, mark: Mark, ctx: &mut Ctx<Self>) {
        self.backend
            .marked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(mark);
        ctx.update(|state| {
            state.ink = mark.ink;
            state.cursor = mark.cursor;
        });
    }

    fn sample(&mut self, ctx: &mut Ctx<Self>) {
        self.backend.call("sample");
        ctx.update(|state| {
            state.load = Some(Load {
                total: 0.5,
                cores: vec![0.25, 0.75],
            });
        });
    }

    fn hold(&mut self, _hold: &SampleHold, _ctx: &mut Ctx<Self>) {
        self.backend.call("hold");
    }

    fn serve(&mut self, _ctx: &mut Ctx<Self>) {
        self.backend.call("serve");
    }

    fn unserve(&mut self, _ctx: &mut Ctx<Self>) {
        self.backend.call("unserve");
    }

    fn look_up(&mut self, lookup: &Lookup, ctx: &mut Ctx<Self>) {
        self.backend.call("look up");
        let found = ctx
            .published()
            .items
            .iter()
            .filter(|item| item.name.contains(&lookup.text))
            .cloned()
            .collect();
        ctx.answer(lookup, found);
        let mut lookups = self
            .backend
            .lookups
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !lookups.contains(lookup) {
            lookups.push(lookup.clone());
        }
    }

    fn forget(&mut self, _lookup: &Lookup, _ctx: &mut Ctx<Self>) {
        self.backend.call("forget");
    }
}

/// An item at the quiet level, without a charge.
pub(crate) fn item(id: &str, name: &str) -> Item {
    Item {
        id: id.into(),
        name: name.into(),
        level: Level::Quiet,
        charge: None,
    }
}
