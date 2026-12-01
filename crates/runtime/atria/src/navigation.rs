//! Key navigation: the keyboard cursor the runtime keeps for a window with
//! `LayerWindow.key-navigation`. It sees arrows, Return and Space before Slint does (the
//! platform's input hook), lists the elements of the window's tree that have an `accessible-id`, a
//! role and a default, increment or decrement action, and moves between them by geometry. The
//! config learns where it is through the `KeyNavigation` global. The window keeps an id and a
//! rectangle, never a handle: nothing runs at rest, and one walk of the tree runs per key. A held
//! arrow moves on with each repeat; a held Return or Space activates once.
//!
//! The walk is Slint's own accessibility tree (`ItemRc`), the one the element queries list; it
//! needs no test mode.

use std::{cell::RefCell, ops::ControlFlow, rc::Rc, time::Instant};

use atria_wayland::InputEvent;
use i_slint_core::{
    accessibility::{AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction},
    item_tree::{ItemTreeRc, ParentItemTraversalMode},
    items::{AccessibleRole, Clip, Flickable, ItemRc, TextInput},
    window::WindowInner,
};
use slint::{ComponentHandle as _, SharedString, Weak, platform::Key};
use slint_interpreter::{ComponentInstance, Value};

/// The library global that shows the cursor to the config.
const GLOBAL: &str = "KeyNavigation";

/// Where an arrow points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// A rectangle in the coordinates of the tree it is in.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Rect {
    fn right(self) -> f32 {
        self.x + self.width
    }

    fn bottom(self) -> f32 {
        self.y + self.height
    }

    fn centre(self) -> (f32, f32) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

/// The element that comes first in reading order: the top one, the leftmost of those. `None` for
/// no rectangles.
fn first(rects: &[Rect]) -> Option<usize> {
    rects
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)))
        .map(|(index, _)| index)
}

/// The element a key toward `direction` moves to from `from`, which is `skip` among `rects` unless
/// the element is gone: a port of Android's `FocusFinder.isBetterCandidate`. A candidate lies in
/// the direction (`isCandidate`: its far edge is beyond `from`'s far edge, and its near edge
/// beyond `from`'s near edge or its far one beyond it). One in the beam (overlapping `from` across
/// the arrow's axis) beats one outside it when that one is not wholly in the direction, always
/// sideways, and vertically only when its near edge is nearer than the other's far edge; any
/// other pair goes to the lowest `13 * major² + minor²`, with `major` the gap along the arrow
/// between the near edges (0 when they touch) and `minor` the offset between the centres across
/// it. `None` when nothing lies that way: the cursor stays.
fn nearest(rects: &[Rect], from: Rect, skip: Option<usize>, direction: Direction) -> Option<usize> {
    rects
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != skip)
        .filter(|(_, rect)| is_candidate(from, **rect, direction))
        .fold(None::<(usize, Rect)>, |best, (index, rect)| match best {
            Some((_, current)) if !is_better(from, *rect, current, direction) => best,
            _ => Some((index, *rect)),
        })
        .map(|(index, _)| index)
}

/// `FocusFinder.isCandidate`: whether `rect` lies toward `direction` from `from`.
fn is_candidate(from: Rect, rect: Rect, direction: Direction) -> bool {
    match direction {
        Direction::Left => {
            (from.right() > rect.right() || from.x >= rect.right()) && from.x > rect.x
        }
        Direction::Right => {
            (from.x < rect.x || from.right() <= rect.x) && from.right() < rect.right()
        }
        Direction::Up => {
            (from.bottom() > rect.bottom() || from.y >= rect.bottom()) && from.y > rect.y
        }
        Direction::Down => {
            (from.y < rect.y || from.bottom() <= rect.y) && from.bottom() < rect.bottom()
        }
    }
}

/// `FocusFinder.isBetterCandidate` for two candidates: whether `a` beats `b`; a tie keeps `b`.
fn is_better(from: Rect, a: Rect, b: Rect, direction: Direction) -> bool {
    if beam_beats(from, a, b, direction) {
        return true;
    }
    if beam_beats(from, b, a, direction) {
        return false;
    }
    weighted_distance(from, a, direction) < weighted_distance(from, b, direction)
}

/// `FocusFinder.beamBeats`: whether `a`, in the beam while `b` is not, wins without the distance.
fn beam_beats(from: Rect, a: Rect, b: Rect, direction: Direction) -> bool {
    if in_beam(from, b, direction) || !in_beam(from, a, direction) {
        return false;
    }
    let wholly_beyond = match direction {
        Direction::Left => from.x >= b.right(),
        Direction::Right => from.right() <= b.x,
        Direction::Up => from.y >= b.bottom(),
        Direction::Down => from.bottom() <= b.y,
    };
    if !wholly_beyond || matches!(direction, Direction::Left | Direction::Right) {
        return true;
    }
    major_distance(from, a, direction) < major_distance_to_far_edge(from, b, direction)
}

/// `FocusFinder.beamsOverlap`: whether `rect` overlaps `from` across the arrow's axis.
fn in_beam(from: Rect, rect: Rect, direction: Direction) -> bool {
    match direction {
        Direction::Left | Direction::Right => spans(rect.y, rect.bottom(), from.y, from.bottom()),
        Direction::Up | Direction::Down => spans(rect.x, rect.right(), from.x, from.right()),
    }
}

/// `FocusFinder.majorAxisDistance`: the gap along the arrow between the near edges, at least 0.
fn major_distance(from: Rect, rect: Rect, direction: Direction) -> f32 {
    match direction {
        Direction::Left => from.x - rect.right(),
        Direction::Right => rect.x - from.right(),
        Direction::Up => from.y - rect.bottom(),
        Direction::Down => rect.y - from.bottom(),
    }
    .max(0.0)
}

/// `FocusFinder.majorAxisDistanceToFarEdge`: from `from`'s near edge to `rect`'s far edge, at
/// least 1.
fn major_distance_to_far_edge(from: Rect, rect: Rect, direction: Direction) -> f32 {
    match direction {
        Direction::Left => from.x - rect.x,
        Direction::Right => rect.right() - from.right(),
        Direction::Up => from.y - rect.y,
        Direction::Down => rect.bottom() - from.bottom(),
    }
    .max(1.0)
}

/// `FocusFinder.getWeightedDistanceFor` with `minorAxisDistance`: lower is nearer.
fn weighted_distance(from: Rect, rect: Rect, direction: Direction) -> f32 {
    let major = major_distance(from, rect, direction);
    let (from_x, from_y) = from.centre();
    let (x, y) = rect.centre();
    let minor = match direction {
        Direction::Left | Direction::Right => (from_y - y).abs(),
        Direction::Up | Direction::Down => (from_x - x).abs(),
    };
    13.0 * major * major + minor * minor
}

/// Whether the ranges `a_start..a_end` and `b_start..b_end` overlap.
fn spans(a_start: f32, a_end: f32, b_start: f32, b_end: f32) -> bool {
    a_start < b_end && b_start < a_end
}

/// An element the cursor can rest on.
struct Found {
    item: ItemRc,
    id: SharedString,
    rect: Rect,
    /// Has a default action: Return and Space run it.
    activates: bool,
    /// Has increment and decrement actions: Left and Right run them.
    steps: bool,
}

impl Found {
    /// The element of `item`, when it takes part: an `accessible-id`, a role, and a default or
    /// increment and decrement action, enabled and on screen. The cheap tests come first, since
    /// most items fail them.
    fn of(item: &ItemRc) -> Option<Self> {
        if item.accessible_role() == AccessibleRole::None {
            return None;
        }
        let supported = item.supported_accessibility_actions();
        let activates = supported.contains(SupportedAccessibilityAction::Default);
        let steps = supported.contains(
            SupportedAccessibilityAction::Increment | SupportedAccessibilityAction::Decrement,
        );
        if !activates && !steps {
            return None;
        }
        let id = item
            .accessible_string_property(AccessibleStringProperty::Id)
            .filter(|id| !id.is_empty())?;
        if item
            .accessible_string_property(AccessibleStringProperty::Enabled)
            .is_some_and(|enabled| enabled == "false")
            || !on_screen_or_scrolled_away(item)
        {
            return None;
        }
        Some(Self {
            item: item.clone(),
            id,
            rect: window_rect(item),
            activates,
            steps,
        })
    }
}

/// Whether `item` would be on screen if no `Flickable` had scrolled it away, so that Down at the
/// last visible row of a list reaches the rows beyond it. Slint's own `ItemRc::is_visible` is
/// false for those, as it is for an item a `visible: false` or a plain `clip` hides, which stay
/// out here. A `Flickable` that clips the item stands for it from then on: the `Flickable` has to
/// be on screen in the clips around it.
fn on_screen_or_scrolled_away(item: &ItemRc) -> bool {
    let mut subject = window_rect(item);
    let mut parent = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(ancestor) = parent {
        if let Some(clip) = ancestor.downcast::<Clip>()
            && clip.as_pin_ref().is_visibility_clip()
            && clip.as_pin_ref().clip()
        {
            return false;
        }
        if ancestor.borrow().as_ref().clips_children() {
            let clip = window_rect(&ancestor);
            if !overlaps(subject, clip) {
                if ancestor.downcast::<Flickable>().is_none()
                    || clip.width <= 0.0
                    || clip.height <= 0.0
                {
                    return false;
                }
                subject = clip;
            }
        }
        parent = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    true
}

/// `item`'s rectangle in its window.
fn window_rect(item: &ItemRc) -> Rect {
    let geometry = item.geometry();
    let origin = item.map_to_window(geometry.origin);
    Rect {
        x: origin.x,
        y: origin.y,
        width: geometry.size.width,
        height: geometry.size.height,
    }
}

/// Whether two rectangles share any point; `clip` has an area.
fn overlaps(subject: Rect, clip: Rect) -> bool {
    clip.width > 0.0
        && clip.height > 0.0
        && clip.right() >= subject.x
        && clip.bottom() >= subject.y
        && clip.x <= subject.right()
        && clip.y <= subject.bottom()
}

/// The elements of `tree` the cursor can rest on, in tree order.
fn list(tree: &ItemTreeRc) -> Vec<Found> {
    let mut found = Vec::new();
    ItemRc::new_root(tree.clone()).visit_descendants(|item| {
        found.extend(Found::of(item));
        ControlFlow::<()>::Continue(())
    });
    found
}

/// What a key means to the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pressed {
    Move(Direction),
    Activate,
}

impl Pressed {
    fn of(text: &str) -> Option<Self> {
        let mut chars = text.chars();
        let (key, None) = (chars.next()?, chars.next()) else {
            return None;
        };
        Some(if key == char::from(Key::UpArrow) {
            Self::Move(Direction::Up)
        } else if key == char::from(Key::DownArrow) {
            Self::Move(Direction::Down)
        } else if key == char::from(Key::LeftArrow) {
            Self::Move(Direction::Left)
        } else if key == char::from(Key::RightArrow) {
            Self::Move(Direction::Right)
        } else if key == char::from(Key::Return) || key == ' ' {
            Self::Activate
        } else {
            return None;
        })
    }
}

/// Whether a text input has the keyboard focus in `window`, which then keeps every key.
fn text_has_focus(window: &slint::Window) -> bool {
    WindowInner::from_pub(window)
        .focus_item
        .borrow()
        .upgrade()
        .is_some_and(|item| {
            item.downcast::<TextInput>().is_some()
                || item.accessible_role() == AccessibleRole::TextInput
        })
}

/// Where the cursor is.
struct Placed {
    id: SharedString,
    /// The last rectangle the element had, where the next key starts when the element is gone.
    rect: Rect,
    /// The window whose tree the element is in: a popup has its own, with its own coordinates.
    tree: usize,
}

#[derive(Default)]
struct State {
    placed: Option<Placed>,
    visible: bool,
    /// The key whose press the cursor took, so that its release stays from Slint too.
    taken: Option<SharedString>,
}

/// The cursor of one window.
pub(crate) struct Navigator {
    instance: Weak<ComponentInstance>,
    /// Whether the config imports `KeyNavigation`; the cursor works without, unseen.
    shown_to_config: bool,
    state: RefCell<State>,
}

impl Navigator {
    pub(crate) fn new(instance: &ComponentInstance) -> Self {
        Self {
            instance: instance.as_weak(),
            shown_to_config: instance
                .definition()
                .globals()
                .any(|global| global == GLOBAL),
            state: RefCell::default(),
        }
    }

    /// The platform's input hook: whether the cursor took `input`.
    pub(crate) fn handle(&self, target: &slint::Window, input: InputEvent<'_>) -> bool {
        match input {
            InputEvent::PointerMoved => {
                self.set_visible(false);
                false
            }
            InputEvent::Key {
                text,
                pressed: false,
                ..
            } => self
                .state
                .borrow_mut()
                .taken
                .take_if(|taken| taken == text)
                .is_some(),
            InputEvent::Key {
                text,
                pressed: true,
                repeat,
            } => {
                if text_has_focus(target) {
                    return false;
                }
                let Some(pressed) = Pressed::of(text) else {
                    return false;
                };
                if repeat && pressed == Pressed::Activate {
                    // the press acted already; its repeats stay from Slint when the press did
                    return self.state.borrow().taken.as_ref() == Some(text);
                }
                let took = self.press(target, pressed);
                if took {
                    self.state.borrow_mut().taken = Some(text.clone());
                }
                took
            }
        }
    }

    /// Implements `KeyNavigation.reset()` in the config, which clears the cursor as a hide does.
    pub(crate) fn connect_reset(self: &Rc<Self>) {
        if !self.shown_to_config {
            return;
        }
        let Some(instance) = self.instance.upgrade() else {
            return;
        };
        let navigator = Rc::clone(self);
        if let Err(error) = instance.set_global_callback(GLOBAL, "reset", move |_| {
            navigator.clear();
            Value::Void
        }) {
            tracing::error!(
                error = &error as &dyn std::error::Error,
                "implementing KeyNavigation.reset"
            );
        }
    }

    /// Clears the cursor, as when the window hides.
    pub(crate) fn clear(&self) {
        {
            let mut state = self.state.borrow_mut();
            if state.placed.is_none() && !state.visible {
                return;
            }
            *state = State::default();
        }
        self.publish(None, false);
    }

    /// Runs one key; whether the cursor took it, with one line at `debug` on what it cost.
    fn press(&self, target: &slint::Window, pressed: Pressed) -> bool {
        let started = Instant::now();
        let Some(tree) = WindowInner::from_pub(target).try_component() else {
            return false;
        };
        let found = list(&tree);
        let walk = started.elapsed();
        if found.is_empty() {
            return false;
        }
        let took = self.act(&found, target, pressed);
        tracing::debug!(
            elements = found.len(),
            walk_us = walk.as_micros(),
            total_us = started.elapsed().as_micros(),
            "key navigation"
        );
        took
    }

    /// What `pressed` does with the elements `found` in `target`'s tree. No borrow of the state is
    /// held across a call into the config, whose actions may hide the window and so clear the
    /// cursor.
    fn act(&self, found: &[Found], target: &slint::Window, pressed: Pressed) -> bool {
        let tree_id = std::ptr::from_ref(target).addr();
        let (placed, visible) = {
            let state = self.state.borrow();
            (
                state
                    .placed
                    .as_ref()
                    .filter(|placed| placed.tree == tree_id)
                    .map(|placed| (placed.id.clone(), placed.rect)),
                state.visible,
            )
        };
        let current = placed
            .as_ref()
            .and_then(|(id, _)| found.iter().position(|element| element.id == *id));
        match pressed {
            Pressed::Activate => {
                let Some(element) = current
                    .filter(|_| visible)
                    .and_then(|index| found.get(index))
                    .filter(|element| element.activates)
                else {
                    return false;
                };
                element
                    .item
                    .accessible_action(&AccessibilityAction::Default);
                true
            }
            Pressed::Move(direction) => {
                let rects: Vec<Rect> = found.iter().map(|element| element.rect).collect();
                let step = match direction {
                    Direction::Left => Some(AccessibilityAction::Decrement),
                    Direction::Right => Some(AccessibilityAction::Increment),
                    Direction::Up | Direction::Down => None,
                };
                let target_index = match (&placed, current) {
                    (None, _) => first(&rects),
                    (Some(_), Some(index))
                        if step.is_some() && found.get(index).is_some_and(|e| e.steps) =>
                    {
                        if let (Some(step), Some(element)) = (&step, found.get(index)) {
                            element.item.accessible_action(step);
                        }
                        Some(index)
                    }
                    (Some((_, rect)), _) => {
                        let from = current
                            .and_then(|index| rects.get(index))
                            .copied()
                            .unwrap_or(*rect);
                        nearest(&rects, from, current, direction).or(current)
                    }
                };
                if let Some(element) = target_index.and_then(|index| found.get(index)) {
                    self.place(element, tree_id);
                }
                true
            }
        }
    }

    /// Puts the cursor on `element` and shows it.
    fn place(&self, element: &Found, tree: usize) {
        {
            let mut state = self.state.borrow_mut();
            state.placed = Some(Placed {
                id: element.id.clone(),
                rect: element.rect,
                tree,
            });
            state.visible = true;
        }
        self.publish(Some((&element.id, element.rect)), true);
    }

    /// Hides the ring while the cursor stays where it is: the pointer took over.
    fn set_visible(&self, visible: bool) {
        {
            let mut state = self.state.borrow_mut();
            if state.visible == visible {
                return;
            }
            state.visible = visible;
        }
        self.set("visible", Value::Bool(visible));
    }

    /// Writes the `KeyNavigation` global.
    fn publish(&self, at: Option<(&SharedString, Rect)>, visible: bool) {
        let (id, rect) = at.map_or((SharedString::new(), Rect::default()), |(id, rect)| {
            (id.clone(), rect)
        });
        self.set("at", Value::String(id));
        self.set("x", Value::Number(f64::from(rect.x)));
        self.set("y", Value::Number(f64::from(rect.y)));
        self.set("width", Value::Number(f64::from(rect.width)));
        self.set("height", Value::Number(f64::from(rect.height)));
        self.set("visible", Value::Bool(visible));
    }

    fn set(&self, property: &str, value: Value) {
        if !self.shown_to_config {
            return;
        }
        let Some(instance) = self.instance.upgrade() else {
            return;
        };
        if let Err(error) = instance.set_global_property(GLOBAL, property, value) {
            tracing::warn!(
                property,
                error = &error as &dyn std::error::Error,
                "setting KeyNavigation"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// Two rows of three 10 by 10 cells, 20 apart, in tree order: 0 1 2 / 3 4 5.
    fn grid() -> Vec<Rect> {
        (0..6)
            .map(|cell| {
                #[expect(clippy::cast_precision_loss, reason = "cells are below 6")]
                rect(
                    (cell % 3) as f32 * 20.0,
                    (cell / 3) as f32 * 20.0,
                    10.0,
                    10.0,
                )
            })
            .collect()
    }

    #[test]
    fn the_first_element_is_the_top_leftmost() {
        let mut cells = grid();
        cells.reverse();
        assert_eq!(first(&cells), Some(5), "cell 0, now last");
        let tall = [rect(30.0, 5.0, 10.0, 50.0), rect(0.0, 6.0, 10.0, 10.0)];
        assert_eq!(
            first(&tall),
            Some(0),
            "the higher top edge wins over the left one"
        );
        assert_eq!(first(&[]), None);
    }

    #[test]
    fn an_arrow_moves_to_the_neighbour_in_its_direction() {
        let cells = grid();
        let from = |cell: usize, direction| nearest(&cells, cells[cell], Some(cell), direction);
        assert_eq!(from(0, Direction::Right), Some(1));
        assert_eq!(from(1, Direction::Right), Some(2));
        assert_eq!(from(2, Direction::Left), Some(1));
        assert_eq!(from(1, Direction::Down), Some(4));
        assert_eq!(from(4, Direction::Up), Some(1));
    }

    #[test]
    fn with_nothing_in_the_direction_there_is_no_move() {
        let cells = grid();
        let from = |cell: usize, direction| nearest(&cells, cells[cell], Some(cell), direction);
        assert_eq!(from(0, Direction::Left), None);
        assert_eq!(from(2, Direction::Right), None);
        assert_eq!(from(1, Direction::Up), None);
        assert_eq!(from(4, Direction::Down), None);
    }

    #[test]
    fn the_element_in_line_beats_one_off_to_the_side() {
        // from the wide bar, down: of two buttons the same way off, the one below its middle
        let bar = rect(0.0, 0.0, 100.0, 10.0);
        let cells = [
            bar,
            rect(0.0, 13.0, 10.0, 10.0),
            rect(45.0, 13.0, 10.0, 10.0),
        ];
        assert_eq!(nearest(&cells, bar, Some(0), Direction::Down), Some(2));
        // a short hop sideways costs less than a long way ahead
        let cells = [
            rect(0.0, 0.0, 10.0, 10.0),
            rect(11.0, 8.0, 10.0, 10.0),
            rect(60.0, 0.0, 10.0, 10.0),
        ];
        assert_eq!(
            nearest(&cells, cells[0], Some(0), Direction::Right),
            Some(1)
        );
    }

    #[test]
    fn the_neighbour_in_line_beats_a_wide_element_off_the_axis() {
        // an untrust button, the forget button beside it, and a header up and to the right
        let untrust = rect(1771.0, 94.0, 71.0, 18.0);
        let forget = rect(1848.0, 94.0, 21.0, 18.0);
        let header = rect(1822.0, 24.0, 53.0, 24.0);
        let cells = [untrust, forget, header];
        assert_eq!(nearest(&cells, untrust, Some(0), Direction::Right), Some(1));
        assert_eq!(nearest(&cells, untrust, Some(0), Direction::Up), Some(2));
    }

    #[test]
    fn sideways_an_element_in_the_beam_beats_a_nearer_one_outside_it() {
        let from = rect(0.0, 0.0, 10.0, 10.0);
        let cells = [
            from,
            rect(300.0, 0.0, 10.0, 10.0),
            rect(12.0, 30.0, 10.0, 10.0),
        ];
        assert_eq!(nearest(&cells, from, Some(0), Direction::Right), Some(1));
        let from = rect(300.0, 0.0, 10.0, 10.0);
        let cells = [
            from,
            rect(0.0, 0.0, 10.0, 10.0),
            rect(290.0 - 12.0, 30.0, 10.0, 10.0),
        ];
        assert_eq!(nearest(&cells, from, Some(0), Direction::Left), Some(1));
    }

    #[test]
    fn vertically_an_element_in_the_beam_wins_only_when_it_is_nearer() {
        let from = rect(0.0, 0.0, 10.0, 10.0);
        // an in-beam row just below beats an out-of-beam one further down
        let cells = [
            from,
            rect(0.0, 15.0, 10.0, 10.0),
            rect(30.0, 40.0, 10.0, 10.0),
        ];
        assert_eq!(nearest(&cells, from, Some(0), Direction::Down), Some(1));
        // a far in-beam row loses to an out-of-beam one that starts right below
        let cells = [
            from,
            rect(0.0, 300.0, 10.0, 10.0),
            rect(30.0, 12.0, 10.0, 10.0),
        ];
        assert_eq!(nearest(&cells, from, Some(0), Direction::Down), Some(2));
        let from = rect(0.0, 300.0, 10.0, 10.0);
        let cells = [
            from,
            rect(0.0, 0.0, 10.0, 10.0),
            rect(30.0, 288.0 - 10.0, 10.0, 10.0),
        ];
        assert_eq!(nearest(&cells, from, Some(0), Direction::Up), Some(2));
    }

    #[test]
    fn down_from_a_narrow_header_reaches_the_short_row_not_the_wide_one_below_the_rest() {
        let on = rect(1822.0, 24.0, 53.0, 24.0);
        let row_a = rect(1530.0, 84.0, 241.0, 37.0);
        let row_b = rect(1530.0, 131.0, 241.0, 37.0);
        let row_c = rect(1530.0, 178.0, 345.0, 37.0);
        let cells = [on, row_a, row_b, row_c];
        assert_eq!(nearest(&cells, on, Some(0), Direction::Down), Some(1));
    }

    #[test]
    fn a_vanished_element_starts_from_its_last_rectangle() {
        let cells = grid();
        // the element is gone: no index to skip, and the last rectangle was cell 4's
        assert_eq!(nearest(&cells, cells[4], None, Direction::Left), Some(3));
        assert_eq!(nearest(&cells, cells[4], None, Direction::Up), Some(1));
    }

    #[test]
    fn keys_are_told_by_their_text() {
        assert_eq!(
            Pressed::of(&SharedString::from(Key::UpArrow)),
            Some(Pressed::Move(Direction::Up))
        );
        assert_eq!(
            Pressed::of(&SharedString::from(Key::RightArrow)),
            Some(Pressed::Move(Direction::Right))
        );
        assert_eq!(
            Pressed::of(&SharedString::from(Key::Return)),
            Some(Pressed::Activate)
        );
        assert_eq!(Pressed::of(" "), Some(Pressed::Activate));
        assert_eq!(Pressed::of("a"), None);
        assert_eq!(Pressed::of("  "), None);
        assert_eq!(Pressed::of(&SharedString::from(Key::Escape)), None);
    }

    use slint_interpreter::Value;

    use crate::bridge::tests::window as test_window;

    const WINDOW: &str = r#"
        import { LayerWindow, KeyNavigation, SliderArea } from "@atria/lib.slint";
        component Cell inherits Rectangle {
            in property <string> id;
            callback activated(string);
            width: 50px;
            height: 30px;
            accessible-role: button;
            accessible-id: root.id;
            accessible-action-default => { root.activated(root.id); }
        }
        export component Shown inherits LayerWindow {
            namespace: "navigation";
            key-navigation: true;
            width: 300px;
            height: 200px;
            in-out property <string> log;
            in-out property <float> level: 0.5;
            Cell { x: 0px; y: 0px; id: "a"; activated(id) => { root.log += id; } }
            Cell { x: 60px; y: 0px; id: "b"; activated(id) => { root.log += id; } }
            Cell { x: 0px; y: 40px; id: "c"; activated(id) => { root.log += id; } }
            Cell { x: 60px; y: 40px; id: "off"; accessible-enabled: false; }
            SliderArea {
                x: 0px; y: 140px; width: 170px; height: 20px;
                enabled: false;
                value: root.level;
                accessible-id: "slider-off";
                moved(value) => { root.level = value; }
            }
            Rectangle { x: 120px; y: 0px; width: 50px; height: 30px; accessible-role: button; accessible-action-default => { root.log += "!"; } }
            SliderArea {
                x: 0px; y: 80px; width: 170px; height: 20px;
                value: root.level;
                accessible-id: "slider";
                moved(value) => { root.level = value; }
            }
            field := TextInput { x: 0px; y: 110px; width: 100px; height: 20px; accessible-role: text-input; accessible-id: "field"; }
            public function focus-field() { field.focus(); }
        }
    "#;

    fn key(window: &crate::bridge::Window, navigator: &Navigator, key: Key) -> bool {
        held(window, navigator, key, 0)
    }

    /// Presses `key`, repeats it `repeats` times, and releases it: whether the cursor took it.
    fn held(
        window: &crate::bridge::Window,
        navigator: &Navigator,
        key: Key,
        repeats: usize,
    ) -> bool {
        let text = SharedString::from(key);
        let event = |pressed, repeat| InputEvent::Key {
            text: &text,
            pressed,
            repeat,
        };
        let target = window.instance().window();
        let pressed = navigator.handle(target, event(true, false));
        for _ in 0..repeats {
            assert_eq!(
                navigator.handle(target, event(true, true)),
                pressed,
                "a repeat goes where its press went"
            );
        }
        let released = navigator.handle(target, event(false, false));
        assert_eq!(pressed, released, "a taken key is released from Slint too");
        pressed
    }

    fn property(window: &crate::bridge::Window, name: &str) -> Value {
        window.instance().get_property(name).unwrap()
    }

    fn at(window: &crate::bridge::Window) -> Value {
        window
            .instance()
            .get_global_property("KeyNavigation", "at")
            .unwrap()
    }

    #[test]
    fn the_walk_lists_the_elements_that_act_with_an_id() {
        let window = test_window(WINDOW);
        let tree = WindowInner::from_pub(window.instance().window()).component();
        let ids: Vec<String> = list(&tree)
            .iter()
            .map(|found| found.id.to_string())
            .collect();
        assert_eq!(
            ids,
            ["a", "b", "c", "slider"],
            "a disabled slider is not one"
        );
    }

    #[test]
    fn keys_place_move_and_activate_and_the_config_reads_where_the_cursor_is() {
        let window = test_window(WINDOW);
        let navigator = Navigator::new(window.instance());
        assert!(
            !key(&window, &navigator, Key::Return),
            "no cursor, no activation"
        );
        assert!(key(&window, &navigator, Key::DownArrow));
        assert_eq!(at(&window), Value::String("a".into()));
        assert_eq!(
            window
                .instance()
                .get_global_property("KeyNavigation", "visible")
                .unwrap(),
            Value::Bool(true)
        );
        assert!(key(&window, &navigator, Key::RightArrow));
        assert_eq!(at(&window), Value::String("b".into()));
        assert!(key(&window, &navigator, Key::Return));
        assert_eq!(property(&window, "log"), Value::String("b".into()));
        assert!(key(&window, &navigator, Key::LeftArrow));
        assert!(key(&window, &navigator, Key::DownArrow));
        assert_eq!(
            at(&window),
            Value::String("c".into()),
            "the disabled one is skipped over"
        );
        assert!(
            key(&window, &navigator, Key::LeftArrow),
            "nowhere to go is still the cursor's key"
        );
        assert_eq!(at(&window), Value::String("c".into()));
        let width = window
            .instance()
            .get_global_property("KeyNavigation", "width")
            .unwrap();
        assert_eq!(width, Value::Number(50.0));
        assert!(!key(&window, &navigator, Key::Escape));
    }

    #[test]
    fn a_held_arrow_moves_on_and_a_held_return_activates_once() {
        let window = test_window(WINDOW);
        let navigator = Navigator::new(window.instance());
        assert!(held(&window, &navigator, Key::DownArrow, 2));
        assert_eq!(at(&window), Value::String("slider".into()));
        key(&window, &navigator, Key::UpArrow);
        key(&window, &navigator, Key::UpArrow);
        assert_eq!(at(&window), Value::String("a".into()));
        assert!(held(&window, &navigator, Key::Return, 3));
        assert_eq!(property(&window, "log"), Value::String("a".into()));
        navigator.clear();
        assert!(
            !held(&window, &navigator, Key::Return, 2),
            "the repeats of a press the cursor didn't take reach Slint"
        );
    }

    #[test]
    fn left_and_right_step_a_slider_and_a_text_field_keeps_its_keys() {
        let window = test_window(WINDOW);
        let navigator = Navigator::new(window.instance());
        for _ in 0..3 {
            key(&window, &navigator, Key::DownArrow);
        }
        assert_eq!(at(&window), Value::String("slider".into()));
        key(&window, &navigator, Key::RightArrow);
        assert_eq!(property(&window, "level"), Value::Number(0.55));
        assert_eq!(at(&window), Value::String("slider".into()));
        window.instance().invoke("focus-field", &[]).unwrap();
        assert!(
            !key(&window, &navigator, Key::UpArrow),
            "a text input has the focus"
        );
        assert!(!key(&window, &navigator, Key::Return));
        assert_eq!(at(&window), Value::String("slider".into()));
    }

    #[test]
    fn the_pointer_hides_the_cursor_and_clearing_empties_it() {
        let window = test_window(WINDOW);
        let navigator = Navigator::new(window.instance());
        key(&window, &navigator, Key::DownArrow);
        let visible = || {
            window
                .instance()
                .get_global_property("KeyNavigation", "visible")
                .unwrap()
        };
        assert_eq!(visible(), Value::Bool(true));
        assert!(!navigator.handle(window.instance().window(), InputEvent::PointerMoved));
        assert_eq!(visible(), Value::Bool(false));
        assert_eq!(at(&window), Value::String("a".into()));
        assert!(
            !key(&window, &navigator, Key::Return),
            "a hidden cursor activates nothing"
        );
        navigator.clear();
        assert_eq!(at(&window), Value::String("".into()));
    }

    #[test]
    fn reset_from_the_config_restarts_the_cursor_at_the_first_element() {
        let window = test_window(WINDOW);
        let navigator = Rc::new(Navigator::new(window.instance()));
        navigator.connect_reset();
        key(&window, &navigator, Key::DownArrow);
        key(&window, &navigator, Key::DownArrow);
        assert_eq!(at(&window), Value::String("c".into()));
        window
            .instance()
            .invoke_global("KeyNavigation", "reset", &[])
            .unwrap();
        assert_eq!(at(&window), Value::String("".into()));
        assert_eq!(
            window
                .instance()
                .get_global_property("KeyNavigation", "visible")
                .unwrap(),
            Value::Bool(false)
        );
        assert!(
            navigator.state.borrow().placed.is_none(),
            "no last rectangle"
        );
        key(&window, &navigator, Key::DownArrow);
        assert_eq!(at(&window), Value::String("a".into()));
    }
}
