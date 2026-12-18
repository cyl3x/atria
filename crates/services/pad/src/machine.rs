//! The controllers' state machine: input events and the time in, the shell's events, the wheel,
//! and the virtual devices' events out. Pure: the service feeds it what the devices read and
//! wakes it at [`Machine::next_deadline`], which is `None` while nothing is held and no stick
//! points, so an idle service has no timer.
//!
//! # Notes
//!
//! - **Buttons by position,** named after a PlayStation controller (cross is Xbox's A). `xpad`
//!   and `hid-steam` report X (left) as `BTN_NORTH` and Y (top) as `BTN_WEST`, which are swapped
//!   back. The layout for labels is Xbox for `xpad` and Microsoft's and Valve's controllers and
//!   PlayStation for the rest; the state's is that of the controller connected or pressed last. Named buttons
//!   (D-pad, face buttons, L1, R1, L2, R2) go down and up once each as `Event::Button`; one that
//!   two sources hold (the D-pad and the left stick) goes up with the last. The left stick pushed
//!   past 0.6 is the D-pad until it's back under 0.35; analog triggers count as L2 and R2 (0.5 and
//!   0.35), only on controllers without trigger buttons (a DualSense has both).
//! - **Shell keys** (`Event::Key`): the D-pad, repeating after 350 ms and then every 80 ms, cross,
//!   circle, L1, and R1.
//! - **The wheel:** the PS button held 0.4 s opens it (`PadState::wheel`), and nothing asks for
//!   longer: held for seconds, it switches a PlayStation controller off. While it's open, the left
//!   stick of the controller that opened it is published when it moved 0.02 from what was published
//!   or came back to the centre, so a slow push adds up to a step. `close_wheel` closes it; so do
//!   that controller going away and a lock.
//! - **No timer while idle:** the state machine is pure and names its next deadline: the long
//!   press, a repeat, or the next pointer motion (120 per second, only while a stick is out in
//!   desktop mode). Without one, a run waits on its descriptors alone.
//! - **Dropped events:** after `SYN_DROPPED` the controller's buttons are let go of and the rest of
//!   the frame is dropped, rather than a missed release leaving a key repeating.

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::time::Instant;

use crate::codes::{
    ABS_HAT0X, ABS_HAT0Y, ABS_RX, ABS_RY, ABS_RZ, ABS_X, ABS_Y, ABS_Z, BTN_DPAD_DOWN,
    BTN_DPAD_LEFT, BTN_DPAD_RIGHT, BTN_DPAD_UP, BTN_EAST, BTN_LEFT, BTN_MODE, BTN_NORTH, BTN_RIGHT,
    BTN_SELECT, BTN_SOUTH, BTN_START, BTN_THUMBL, BTN_THUMBR, BTN_TL, BTN_TL2, BTN_TR, BTN_TR2,
    BTN_WEST, EV_ABS, EV_KEY, EV_SYN, KEY_DOWN, KEY_ENTER, KEY_ESC, KEY_LEFT, KEY_RIGHT, KEY_UP,
    SYN_DROPPED, SYN_REPORT,
};
use crate::description::{Axis, Description};
use crate::event::RawEvent;
use crate::pointer::Pointer;
use crate::{Button, Controller, ControllerId, Event, Key, KeysTo, Layout, Stick};

/// How long the PS button is held before the wheel opens. Never longer: held for seconds, it
/// switches a `PlayStation` controller off.
pub(crate) const LONG_PRESS: Duration = Duration::from_millis(400);
/// Until a held D-pad direction repeats, then between repeats.
pub(crate) const REPEAT_DELAY: Duration = Duration::from_millis(350);
pub(crate) const REPEAT_RATE: Duration = Duration::from_millis(80);
/// Smaller movements of the wheel's stick aren't published.
const STICK_STEP: f64 = 0.02;
/// Of a stick's travel, what doesn't move the pointer.
const DEADZONE: f64 = 0.15;
/// Pixels per second at full deflection, before [`acceleration`].
const POINTER_SPEED: f64 = 1400.0;
/// Wheel notches per second at full deflection.
const SCROLL_SPEED: f64 = 14.0;
/// Between pointer motions while a stick is out: 120 per second.
pub(crate) const MOTION_TICK: Duration = Duration::from_nanos(1_000_000_000 / 120);
/// The longest motion step, should the services thread fall behind.
const MOTION_MAX: Duration = Duration::from_millis(50);
/// Hysteresis for analog triggers, so one resting near the line doesn't chatter.
const TRIGGER_DOWN: f64 = 0.5;
const TRIGGER_UP: f64 = 0.35;
/// Hysteresis for the left stick as a second D-pad.
const FLICK_DOWN: f64 = 0.6;
const FLICK_UP: f64 = 0.35;

/// What a step of the machine produces, in order.
#[derive(Debug, Default)]
pub(crate) struct Out {
    /// For the shell.
    pub(crate) events: Vec<Event>,
    /// For the virtual pointer and keyboard, frames ended by `SYN_REPORT`.
    pub(crate) desktop: Vec<RawEvent>,
}

#[derive(Debug, Default)]
pub(crate) struct Machine {
    /// In the order they came.
    pads: Vec<Pad>,
    shared: Shared,
}

/// What isn't a controller's own.
#[derive(Debug, Default)]
struct Shared {
    /// The open wheel: the controller that opened it, and its left stick as last published.
    wheel: Option<(ControllerId, Stick)>,
    keys_to: KeysTo,
    /// The session is locking or locked: the wheel stays shut.
    locked: bool,
    /// Present while desktop mode's virtual devices exist.
    pointer: Option<Pointer>,
    layout: Layout,
    /// The last pointer motion, while a stick is out in desktop mode.
    motion: Option<Instant>,
}

#[derive(Debug)]
struct Pad {
    id: ControllerId,
    name: String,
    layout: Layout,
    /// xpad and hid-steam report X (left) as `BTN_NORTH` and Y (top) as `BTN_WEST`: by Xbox label,
    /// not by position.
    by_label: bool,
    /// Since when the PS button is held, until the wheel opens.
    mode_since: Option<Instant>,
    /// When each held D-pad direction repeats next, while the shell takes the keys.
    repeats: Directions<Option<Instant>>,
    hat_x: i32,
    hat_y: i32,
    /// The direction the left stick holds as a D-pad button.
    flicked: Option<Direction>,
    ranges: Ranges,
    left: Stick,
    right: Stick,
    /// Analog triggers, only on controllers without trigger buttons; a `DualSense` has both.
    l2: Option<Trigger>,
    r2: Option<Trigger>,
    /// How many sources hold each button down: the D-pad and the stick can hold the same one.
    held: BTreeMap<Button, u8>,
    /// Events are dropped until the frame after a `SYN_DROPPED` ends.
    dropping: bool,
}

#[derive(Debug, Default)]
struct Ranges {
    x: Option<Range>,
    y: Option<Range>,
    rx: Option<Range>,
    ry: Option<Range>,
}

/// A stick axis's range, to normalise its values around the centre.
#[derive(Debug, Clone, Copy)]
struct Range {
    center: f64,
    half: f64,
    flat: f64,
}

#[derive(Debug)]
struct Trigger {
    min: f64,
    span: f64,
    pulled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Default)]
struct Directions<T> {
    up: T,
    down: T,
    left: T,
    right: T,
}

impl Machine {
    /// Adds a controller described by `description`; its layout becomes the state's.
    pub(crate) fn add(&mut self, id: ControllerId, description: &Description) {
        let pad = Pad::new(id, description);
        self.shared.layout = pad.layout;
        self.pads.push(pad);
    }

    /// Removes a controller: its buttons go up, the wheel it holds closes, and nothing it held
    /// stays pressed on the virtual devices.
    pub(crate) fn remove(&mut self, id: ControllerId, now: Instant, out: &mut Out) {
        let Some(index) = self.pads.iter().position(|pad| pad.id == id) else {
            return;
        };
        let mut pad = self.pads.remove(index);
        self.shared.release_buttons(&mut pad, out);
        if self.shared.wheel.is_some_and(|(owner, _)| owner == id) {
            self.shared.wheel = None;
        }
        if let Some(pointer) = &mut self.shared.pointer {
            pointer.release_all(&mut out.desktop);
        }
        self.settle(now);
    }

    /// Applies events a controller sent, read at `now`.
    pub(crate) fn input(
        &mut self,
        id: ControllerId,
        events: &[RawEvent],
        now: Instant,
        out: &mut Out,
    ) {
        let Some(pad) = self.pads.iter_mut().find(|pad| pad.id == id) else {
            return;
        };
        for &event in events {
            self.shared.event(pad, event, now, out);
        }
        self.settle(now);
    }

    /// Does what's due at `now`: opens the wheel, repeats keys, moves the pointer.
    pub(crate) fn tick(&mut self, now: Instant, out: &mut Out) {
        for pad in &mut self.pads {
            if let Some(since) = pad.mode_since
                && self.shared.wheel.is_none()
                && now >= since + LONG_PRESS
            {
                pad.mode_since = None;
                // the stick points at the wheel now
                if let Some(flicked) = pad.flicked.take() {
                    self.shared.press(pad, flicked.button(), false, out);
                }
                self.shared.wheel = Some((pad.id, pad.left));
            }
            for direction in Direction::ALL {
                let repeat = pad.repeats.get_mut(direction);
                if repeat.is_some_and(|due| now >= due) {
                    *repeat = Some(now + REPEAT_RATE);
                    out.events.push(Event::Key(direction.key()));
                }
            }
        }
        self.motion(now, out);
        self.settle(now);
    }

    /// When [`tick`](Self::tick) has something to do next; `None` while nothing is held that
    /// repeats or opens the wheel and no stick points.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let wheel_closed = self.shared.wheel.is_none();
        self.pads
            .iter()
            .flat_map(|pad| {
                let long_press = pad
                    .mode_since
                    .filter(|_| wheel_closed)
                    .map(|since| since + LONG_PRESS);
                let repeats = Direction::ALL
                    .iter()
                    .filter_map(move |&d| *pad.repeats.get(d));
                long_press.into_iter().chain(repeats)
            })
            .chain(self.shared.motion.map(|last| last + MOTION_TICK))
            .min()
    }

    /// The session starts locking or is unlocked. Locking closes the wheel, and a PS button held
    /// then opens nothing, also after the unlock.
    pub(crate) fn lock(&mut self, locked: bool, now: Instant) {
        self.shared.locked = locked;
        if locked {
            self.shared.wheel = None;
            for pad in &mut self.pads {
                pad.mode_since = None;
            }
        }
        self.settle(now);
    }

    /// The shell closed the wheel: the stick is no longer published.
    pub(crate) fn close_wheel(&mut self, now: Instant) {
        self.shared.wheel = None;
        self.settle(now);
    }

    /// Where desktop mode's keys go. Nothing stays held or repeating where they went before.
    pub(crate) fn keys_to(&mut self, keys_to: KeysTo, out: &mut Out) {
        let was_apps = self.shared.apps();
        self.shared.keys_to = keys_to;
        self.rerouted(was_apps, out);
    }

    /// Whether the virtual pointer and keyboard exist. Turning them off releases what they hold.
    pub(crate) fn set_pointer(&mut self, on: bool, now: Instant, out: &mut Out) {
        let was_apps = self.shared.apps();
        if on {
            self.shared.pointer.get_or_insert_default();
        } else if let Some(mut pointer) = self.shared.pointer.take() {
            pointer.release_all(&mut out.desktop);
        }
        self.rerouted(was_apps, out);
        self.settle(now);
    }

    pub(crate) fn controllers(&self) -> Vec<Controller> {
        self.pads
            .iter()
            .map(|pad| Controller {
                id: pad.id,
                name: pad.name.clone(),
                layout: pad.layout,
            })
            .collect()
    }

    pub(crate) fn layout(&self) -> Layout {
        self.shared.layout
    }

    pub(crate) fn wheel(&self) -> Option<Stick> {
        self.shared.wheel.map(|(_, stick)| stick)
    }

    fn rerouted(&mut self, was_apps: bool, out: &mut Out) {
        let apps = self.shared.apps();
        if was_apps
            && !apps
            && let Some(pointer) = &mut self.shared.pointer
        {
            for code in [KEY_UP, KEY_DOWN, KEY_LEFT, KEY_RIGHT, KEY_ENTER, KEY_ESC] {
                pointer.key(code, false, &mut out.desktop);
            }
        }
        if apps && !was_apps {
            for pad in &mut self.pads {
                pad.repeats = Directions::default();
            }
        }
    }

    /// Whether a stick points or scrolls: the left one of a controller not holding the wheel, the
    /// right one of any.
    fn moving(&self) -> bool {
        self.shared.pointer.is_some()
            && self.pads.iter().any(|pad| {
                outside_deadzone(pad.right)
                    || (!self.shared.holds_wheel(pad.id) && outside_deadzone(pad.left))
            })
    }

    /// Starts or ends pointer motion as sticks come out or go back.
    fn settle(&mut self, now: Instant) {
        match (self.moving(), self.shared.motion) {
            (true, None) => self.shared.motion = Some(now),
            (false, Some(_)) => self.shared.motion = None,
            _ => {}
        }
    }

    fn motion(&mut self, now: Instant, out: &mut Out) {
        let Some(last) = self.shared.motion else {
            return;
        };
        if now < last + MOTION_TICK {
            return;
        }
        self.shared.motion = Some(now);
        let seconds = (now - last).min(MOTION_MAX).as_secs_f64();
        let (mut vx, mut vy, mut sx, mut sy) = (0.0, 0.0, 0.0, 0.0);
        for pad in &self.pads {
            if !self.shared.holds_wheel(pad.id) {
                vx += curve(pad.left.x) * POINTER_SPEED;
                vy += curve(pad.left.y) * POINTER_SPEED;
            }
            sx += curve(pad.right.x) * SCROLL_SPEED * seconds;
            sy += curve(pad.right.y) * SCROLL_SPEED * seconds;
        }
        let factor = acceleration(vx.hypot(vy));
        let (dx, dy) = (vx * factor * seconds, vy * factor * seconds);
        if let Some(pointer) = &mut self.shared.pointer {
            pointer.motion(dx, dy, sx, sy, &mut out.desktop);
        }
    }
}

impl Shared {
    /// The D-pad, cross, and circle are keys for the focused window.
    fn apps(&self) -> bool {
        self.pointer.is_some() && self.keys_to == KeysTo::Apps
    }

    fn holds_wheel(&self, id: ControllerId) -> bool {
        self.wheel.is_some_and(|(owner, _)| owner == id)
    }

    fn event(&mut self, pad: &mut Pad, event: RawEvent, now: Instant, out: &mut Out) {
        if pad.dropping {
            pad.dropping = !(event.kind == EV_SYN && event.code == SYN_REPORT);
            return;
        }
        match (event.kind, event.code) {
            (EV_KEY, code) => self.key(pad, code, event.value, now, out),
            (EV_ABS, code) => self.axis(pad, code, event.value, now, out),
            (EV_SYN, SYN_DROPPED) => {
                // what was released meanwhile is lost: let go of everything rather than keep
                // a key repeating
                self.release_buttons(pad, out);
                pad.reset();
                if let Some(pointer) = &mut self.pointer {
                    pointer.release_all(&mut out.desktop);
                }
                self.point(pad);
                pad.dropping = true;
            }
            _ => {}
        }
    }

    fn key(&mut self, pad: &mut Pad, code: u16, value: i32, now: Instant, out: &mut Out) {
        // 2 is the kernel's autorepeat
        let pressed = match value {
            0 => false,
            1 => true,
            _ => return,
        };
        if code == BTN_MODE {
            pad.mode_since = (pressed && !self.locked).then_some(now);
            self.press(pad, Button::Guide, pressed, out);
            return;
        }
        if let Some(direction) = Direction::of_button(code) {
            self.direction(pad, direction, pressed, now, out);
            return;
        }
        if let Some(click) = click(code)
            && let Some(pointer) = &mut self.pointer
        {
            pointer.key(click, pressed, &mut out.desktop);
        }
        if let Some(button) = pad.button(code) {
            self.press(pad, button, pressed, out);
        }
        let apps = self.apps();
        match (code, &mut self.pointer) {
            (BTN_SOUTH, Some(pointer)) if apps => pointer.key(KEY_ENTER, pressed, &mut out.desktop),
            (BTN_EAST, Some(pointer)) if apps => pointer.key(KEY_ESC, pressed, &mut out.desktop),
            // desktop actions, not the shell's
            (BTN_TL | BTN_TR, _) if apps => {}
            _ if pressed => {
                if let Some(key) = shell_key(code) {
                    out.events.push(Event::Key(key));
                }
            }
            _ => {}
        }
    }

    fn direction(
        &mut self,
        pad: &mut Pad,
        direction: Direction,
        pressed: bool,
        now: Instant,
        out: &mut Out,
    ) {
        self.press(pad, direction.button(), pressed, out);
        if self.apps() {
            if let Some(pointer) = &mut self.pointer {
                pointer.key(direction.arrow(), pressed, &mut out.desktop);
            }
        } else if pressed {
            out.events.push(Event::Key(direction.key()));
            *pad.repeats.get_mut(direction) = Some(now + REPEAT_DELAY);
        } else {
            *pad.repeats.get_mut(direction) = None;
        }
    }

    fn axis(&mut self, pad: &mut Pad, code: u16, value: i32, now: Instant, out: &mut Out) {
        match code {
            ABS_HAT0X | ABS_HAT0Y => {
                let (hat, directions) = if code == ABS_HAT0X {
                    (&mut pad.hat_x, [Direction::Left, Direction::Right])
                } else {
                    (&mut pad.hat_y, [Direction::Up, Direction::Down])
                };
                let was = std::mem::replace(hat, value.signum());
                self.hat(pad, was, value.signum(), directions, now, out);
            }
            ABS_Z | ABS_RZ => self.trigger(pad, code, value, out),
            _ => {
                let Some((range, position)) = pad.stick_axis(code) else {
                    return;
                };
                *position = range.normalized(value);
                if code == ABS_X || code == ABS_Y {
                    if self.holds_wheel(pad.id) {
                        self.point(pad);
                    } else {
                        self.flick(pad, out);
                    }
                }
            }
        }
    }

    fn hat(
        &mut self,
        pad: &mut Pad,
        was: i32,
        value: i32,
        [negative, positive]: [Direction; 2],
        now: Instant,
        out: &mut Out,
    ) {
        if was == value {
            return;
        }
        let towards = |value: i32| if value < 0 { negative } else { positive };
        if was != 0 {
            self.direction(pad, towards(was), false, now, out);
        }
        if value != 0 {
            self.direction(pad, towards(value), true, now, out);
        }
    }

    fn trigger(&mut self, pad: &mut Pad, code: u16, value: i32, out: &mut Out) {
        let (trigger, button, evdev) = if code == ABS_Z {
            (&mut pad.l2, Button::L2, BTN_TL2)
        } else {
            (&mut pad.r2, Button::R2, BTN_TR2)
        };
        let Some(trigger) = trigger else {
            return;
        };
        let pull = (f64::from(value) - trigger.min) / trigger.span;
        let pulled = pull
            > if trigger.pulled {
                TRIGGER_UP
            } else {
                TRIGGER_DOWN
            };
        if pulled == trigger.pulled {
            return;
        }
        trigger.pulled = pulled;
        self.press(pad, button, pulled, out);
        if let Some(click) = click(evdev)
            && let Some(pointer) = &mut self.pointer
        {
            pointer.key(click, pulled, &mut out.desktop);
        }
    }

    /// The left stick as D-pad buttons, not shell keys: the axis pushed furthest.
    fn flick(&mut self, pad: &mut Pad, out: &mut Out) {
        let Stick { x, y } = pad.left;
        let reach = x.abs().max(y.abs());
        let towards = match (x.abs() >= y.abs(), x > 0.0, y > 0.0) {
            (true, true, _) => Direction::Right,
            (true, false, _) => Direction::Left,
            (false, _, true) => Direction::Down,
            (false, _, false) => Direction::Up,
        };
        if let Some(flicked) = pad.flicked
            && (reach < FLICK_UP || (reach > FLICK_DOWN && towards != flicked))
        {
            pad.flicked = None;
            self.press(pad, flicked.button(), false, out);
        }
        if pad.flicked.is_none() && reach > FLICK_DOWN {
            pad.flicked = Some(towards);
            self.press(pad, towards.button(), true, out);
        }
    }

    /// Publishes the wheel's stick when it moved a step from what was published, or came back to
    /// the centre.
    fn point(&mut self, pad: &Pad) {
        let Some((owner, published)) = &mut self.wheel else {
            return;
        };
        if *owner != pad.id {
            return;
        }
        let current = pad.left;
        let moved =
            |now: f64, then: f64| (now - then).abs() >= STICK_STEP || (now == 0.0 && then != 0.0);
        if moved(current.x, published.x) || moved(current.y, published.y) {
            *published = current;
        }
    }

    /// A source pressed or released `button`; it goes down with the first source and up with the
    /// last.
    fn press(&mut self, pad: &mut Pad, button: Button, pressed: bool, out: &mut Out) {
        if pressed {
            let held = pad.held.entry(button).or_insert(0);
            *held = held.saturating_add(1);
            if *held != 1 {
                return;
            }
            self.layout = pad.layout;
        } else {
            let Some(held) = pad.held.get_mut(&button) else {
                return;
            };
            *held = held.saturating_sub(1);
            if *held != 0 {
                return;
            }
            pad.held.remove(&button);
        }
        out.events.push(Event::Button { button, pressed });
    }

    fn release_buttons(&mut self, pad: &mut Pad, out: &mut Out) {
        let held: Vec<Button> = pad.held.keys().copied().collect();
        for button in held {
            pad.held.insert(button, 1);
            self.press(pad, button, false, out);
        }
    }
}

impl Pad {
    fn new(id: ControllerId, description: &Description) -> Self {
        let range = |code| description.axis(code).map(Range::new);
        let trigger = |code| {
            // a `DualSense` has both trigger buttons and analog triggers: the buttons count
            if description.has_key(BTN_TR2) {
                None
            } else {
                description.axis(code).map(Trigger::new)
            }
        };
        Self {
            id,
            name: description.name.clone(),
            layout: description.layout(),
            by_label: matches!(description.driver.as_str(), "xpad" | "hid-steam"),
            mode_since: None,
            repeats: Directions::default(),
            hat_x: 0,
            hat_y: 0,
            flicked: None,
            ranges: Ranges {
                x: range(ABS_X),
                y: range(ABS_Y),
                rx: range(ABS_RX),
                ry: range(ABS_RY),
            },
            left: Stick::default(),
            right: Stick::default(),
            l2: trigger(ABS_Z),
            r2: trigger(ABS_RZ),
            held: BTreeMap::new(),
            dropping: false,
        }
    }

    fn button(&self, code: u16) -> Option<Button> {
        Some(match code {
            BTN_SOUTH => Button::Cross,
            BTN_EAST => Button::Circle,
            BTN_NORTH if self.by_label => Button::Square,
            BTN_NORTH => Button::Triangle,
            BTN_WEST if self.by_label => Button::Triangle,
            BTN_WEST => Button::Square,
            BTN_TL => Button::L1,
            BTN_TR => Button::R1,
            BTN_TL2 => Button::L2,
            BTN_TR2 => Button::R2,
            BTN_START => Button::Start,
            BTN_SELECT => Button::Select,
            BTN_THUMBL => Button::L3,
            BTN_THUMBR => Button::R3,
            _ => return None,
        })
    }

    fn stick_axis(&mut self, code: u16) -> Option<(Range, &mut f64)> {
        let (range, position) = match code {
            ABS_X => (self.ranges.x, &mut self.left.x),
            ABS_Y => (self.ranges.y, &mut self.left.y),
            ABS_RX => (self.ranges.rx, &mut self.right.x),
            ABS_RY => (self.ranges.ry, &mut self.right.y),
            _ => return None,
        };
        Some((range?, position))
    }

    /// Forgets what the controller holds, as after letting go of everything. Its buttons are
    /// released by the caller.
    fn reset(&mut self) {
        self.mode_since = None;
        self.repeats = Directions::default();
        self.hat_x = 0;
        self.hat_y = 0;
        self.flicked = None;
        self.left = Stick::default();
        self.right = Stick::default();
        for trigger in [&mut self.l2, &mut self.r2].into_iter().flatten() {
            trigger.pulled = false;
        }
    }
}

impl Range {
    fn new(axis: Axis) -> Self {
        let (min, max) = (f64::from(axis.min), f64::from(axis.max));
        Self {
            center: f64::midpoint(min, max),
            half: ((max - min) / 2.0).max(1.0),
            flat: f64::from(axis.flat),
        }
    }

    fn normalized(self, value: i32) -> f64 {
        let offset = f64::from(value) - self.center;
        if offset.abs() <= self.flat {
            0.0
        } else {
            (offset / self.half).clamp(-1.0, 1.0)
        }
    }
}

impl Trigger {
    fn new(axis: Axis) -> Self {
        Self {
            min: f64::from(axis.min),
            span: (f64::from(axis.max) - f64::from(axis.min)).max(1.0),
            pulled: false,
        }
    }
}

impl Direction {
    const ALL: [Self; 4] = [Self::Up, Self::Down, Self::Left, Self::Right];

    fn of_button(code: u16) -> Option<Self> {
        match code {
            BTN_DPAD_UP => Some(Self::Up),
            BTN_DPAD_DOWN => Some(Self::Down),
            BTN_DPAD_LEFT => Some(Self::Left),
            BTN_DPAD_RIGHT => Some(Self::Right),
            _ => None,
        }
    }

    fn key(self) -> Key {
        match self {
            Self::Up => Key::Up,
            Self::Down => Key::Down,
            Self::Left => Key::Left,
            Self::Right => Key::Right,
        }
    }

    fn button(self) -> Button {
        match self {
            Self::Up => Button::Up,
            Self::Down => Button::Down,
            Self::Left => Button::Left,
            Self::Right => Button::Right,
        }
    }

    fn arrow(self) -> u16 {
        match self {
            Self::Up => KEY_UP,
            Self::Down => KEY_DOWN,
            Self::Left => KEY_LEFT,
            Self::Right => KEY_RIGHT,
        }
    }
}

impl<T> Directions<T> {
    fn get(&self, direction: Direction) -> &T {
        match direction {
            Direction::Up => &self.up,
            Direction::Down => &self.down,
            Direction::Left => &self.left,
            Direction::Right => &self.right,
        }
    }

    fn get_mut(&mut self, direction: Direction) -> &mut T {
        match direction {
            Direction::Up => &mut self.up,
            Direction::Down => &mut self.down,
            Direction::Left => &mut self.left,
            Direction::Right => &mut self.right,
        }
    }
}

/// The shell's key for a button that isn't on the D-pad.
fn shell_key(code: u16) -> Option<Key> {
    match code {
        BTN_SOUTH => Some(Key::Confirm),
        BTN_EAST => Some(Key::Back),
        BTN_TR => Some(Key::Next),
        BTN_TL => Some(Key::Previous),
        _ => None,
    }
}

/// The trigger buttons click in desktop mode.
fn click(code: u16) -> Option<u16> {
    match code {
        BTN_TR2 => Some(BTN_LEFT),
        BTN_TL2 => Some(BTN_RIGHT),
        _ => None,
    }
}

fn outside_deadzone(stick: Stick) -> bool {
    stick.x.abs() > DEADZONE || stick.y.abs() > DEADZONE
}

/// What libinput's default adaptive profile multiplies a pointer's motion by at `speed` pixels per
/// second. A virtual pointer's motion skips libinput, so the stick applies it itself and feels as
/// a mouse does in sway. Slower than 70 px/s the factor rises from
/// 0.3 to 1, up to 400 px/s it is 1, and past that it rises by 1.1 per 1000 px/s to its cap of 2
/// (at about 1310 px/s): libinput's `pointer_accel_profile_linear` at speed 0 (`filter-mouse.c`).
fn acceleration(speed: f64) -> f64 {
    let per_millisecond = speed / 1000.0;
    if per_millisecond < 0.07 {
        10.0 * per_millisecond + 0.3
    } else if per_millisecond < 0.4 {
        1.0
    } else {
        (1.1 * (per_millisecond - 0.4) + 1.0).min(2.0)
    }
}

/// Squared past the dead zone, for fine control near the middle.
fn curve(value: f64) -> f64 {
    let magnitude = value.abs();
    if magnitude <= DEADZONE {
        return 0.0;
    }
    let scaled = (magnitude - DEADZONE) / (1.0 - DEADZONE);
    scaled * scaled * value.signum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::{EV_REL, REL_WHEEL_HI_RES, REL_X};
    use crate::description::tests::{dualsense, xbox};

    const PAD: ControllerId = ControllerId(1);
    const OTHER: ControllerId = ControllerId(2);

    fn key(code: u16, value: i32) -> RawEvent {
        RawEvent::new(EV_KEY, code, value)
    }

    fn abs(code: u16, value: i32) -> RawEvent {
        RawEvent::new(EV_ABS, code, value)
    }

    /// An xpad stick axis's value for a position from -1 to 1.
    fn xbox_stick(position: f64) -> i32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "within the axis's i32 range"
        )]
        let value = (position * 32767.5 - 0.5).round() as i32;
        value
    }

    fn button(button: Button, pressed: bool) -> Event {
        Event::Button { button, pressed }
    }

    fn approx(stick: Option<Stick>, x: f64, y: f64) -> bool {
        stick.is_some_and(|stick| (stick.x - x).abs() < 1e-3 && (stick.y - y).abs() < 1e-3)
    }

    /// A machine with one controller, driven in milliseconds since the start.
    struct Bench {
        machine: Machine,
        start: Instant,
        out: Out,
    }

    impl Bench {
        fn new(description: &Description) -> Self {
            let mut machine = Machine::default();
            machine.add(PAD, description);
            Self {
                machine,
                start: Instant::now(),
                out: Out::default(),
            }
        }

        fn at(&self, ms: u64) -> Instant {
            self.start + Duration::from_millis(ms)
        }

        fn send(&mut self, ms: u64, events: &[RawEvent]) {
            self.send_from(PAD, ms, events);
        }

        fn send_from(&mut self, pad: ControllerId, ms: u64, events: &[RawEvent]) {
            let now = self.at(ms);
            self.machine.input(pad, events, now, &mut self.out);
        }

        fn tick(&mut self, ms: u64) {
            let now = self.at(ms);
            self.machine.tick(now, &mut self.out);
        }

        /// Ticks at every deadline up to `ms`, as the service would.
        fn run_until(&mut self, ms: u64) {
            let end = self.at(ms);
            while let Some(deadline) = self.machine.next_deadline()
                && deadline <= end
            {
                self.machine.tick(deadline, &mut self.out);
            }
        }

        fn deadline_ms(&self) -> Option<u128> {
            self.machine
                .next_deadline()
                .map(|deadline| (deadline - self.start).as_millis())
        }

        fn desktop(&mut self, on: bool) {
            let now = self.at(0);
            self.machine.set_pointer(on, now, &mut self.out);
        }

        fn events(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.out.events)
        }

        fn written(&mut self) -> Vec<RawEvent> {
            std::mem::take(&mut self.out.desktop)
        }

        /// The keys and buttons written to the virtual devices, without the frames' ends.
        fn keys_written(&mut self) -> Vec<(u16, i32)> {
            self.written()
                .into_iter()
                .filter(|event| event.kind == EV_KEY)
                .map(|event| (event.code, event.value))
                .collect()
        }
    }

    #[test]
    fn holding_the_ps_button_400_ms_opens_the_wheel() {
        let mut bench = Bench::new(&dualsense());
        assert_eq!(bench.deadline_ms(), None);
        bench.send(0, &[key(BTN_MODE, 1), RawEvent::REPORT]);
        assert_eq!(bench.deadline_ms(), Some(400));
        bench.tick(399);
        assert_eq!(bench.machine.wheel(), None);
        bench.tick(400);
        assert_eq!(bench.machine.wheel(), Some(Stick::default()));
        assert_eq!(bench.deadline_ms(), None, "nothing further is due");
        assert_eq!(bench.events(), [button(Button::Guide, true)]);
        // letting go doesn't close it, and holding on doesn't open another
        bench.send(2000, &[key(BTN_MODE, 0)]);
        assert!(bench.machine.wheel().is_some());
        assert_eq!(bench.events(), [button(Button::Guide, false)]);
    }

    #[test]
    fn a_lock_closes_the_wheel_and_nothing_opens_it_while_locked() {
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[key(BTN_MODE, 1)]);
        bench.run_until(400);
        assert!(bench.machine.wheel().is_some());

        bench.machine.lock(true, bench.at(500));
        assert_eq!(bench.machine.wheel(), None);
        bench.send(600, &[key(BTN_MODE, 0)]);
        bench.send(700, &[key(BTN_MODE, 1)]);
        assert_eq!(bench.deadline_ms(), None, "no long press while locked");
        bench.tick(2000);
        assert_eq!(bench.machine.wheel(), None);

        // held through the unlock, the button isn't a long press that began before it
        bench.machine.lock(false, bench.at(2100));
        assert_eq!(bench.deadline_ms(), None);
        bench.tick(5000);
        assert_eq!(bench.machine.wheel(), None);
        bench.send(5100, &[key(BTN_MODE, 0), key(BTN_MODE, 1)]);
        bench.run_until(5500);
        assert!(bench.machine.wheel().is_some(), "a new press opens it");
    }

    #[test]
    fn guide_start_select_and_the_stick_clicks_are_named_buttons_without_shell_keys() {
        let mut bench = Bench::new(&dualsense());
        bench.send(
            0,
            &[
                key(BTN_START, 1),
                key(BTN_SELECT, 1),
                key(BTN_THUMBL, 1),
                key(BTN_THUMBR, 1),
                key(BTN_MODE, 1),
            ],
        );
        assert_eq!(
            bench.events(),
            [
                button(Button::Start, true),
                button(Button::Select, true),
                button(Button::L3, true),
                button(Button::R3, true),
                button(Button::Guide, true),
            ]
        );
        bench.send(
            10,
            &[
                key(BTN_START, 0),
                key(BTN_SELECT, 0),
                key(BTN_THUMBL, 0),
                key(BTN_THUMBR, 0),
                key(BTN_MODE, 0),
            ],
        );
        assert_eq!(
            bench.events(),
            [
                button(Button::Start, false),
                button(Button::Select, false),
                button(Button::L3, false),
                button(Button::R3, false),
                button(Button::Guide, false),
            ]
        );
        assert_eq!(bench.machine.wheel(), None);
    }

    #[test]
    fn letting_go_of_the_ps_button_early_opens_nothing_and_leaves_no_timer() {
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[key(BTN_MODE, 1)]);
        bench.send(399, &[key(BTN_MODE, 0)]);
        assert_eq!(bench.deadline_ms(), None);
        bench.run_until(5000);
        assert_eq!(bench.machine.wheel(), None);
    }

    #[test]
    fn the_wheel_publishes_the_left_stick_in_steps_and_at_the_centre() {
        let mut bench = Bench::new(&xbox());
        bench.send(0, &[abs(ABS_X, xbox_stick(0.3))]);
        bench.send(0, &[key(BTN_MODE, 1)]);
        bench.events();
        bench.run_until(400);
        assert!(approx(bench.machine.wheel(), 0.3, 0.0));

        // slow movements add up to a step
        bench.send(410, &[abs(ABS_X, xbox_stick(0.31))]);
        assert!(approx(bench.machine.wheel(), 0.3, 0.0));
        bench.send(420, &[abs(ABS_X, xbox_stick(0.325))]);
        assert!(approx(bench.machine.wheel(), 0.325, 0.0));
        bench.send(430, &[abs(ABS_Y, xbox_stick(-0.5))]);
        assert!(approx(bench.machine.wheel(), 0.325, -0.5));

        // back inside the axis's flat zone is the centre, however small the step
        bench.send(440, &[abs(ABS_Y, xbox_stick(-0.01))]);
        assert!(approx(bench.machine.wheel(), 0.325, -0.01));
        bench.send(450, &[abs(ABS_Y, 0)]);
        assert_eq!(bench.machine.wheel().map(|stick| stick.y), Some(0.0));
        // the stick points at the wheel: no D-pad buttons
        assert_eq!(bench.events(), []);
        assert_eq!(
            bench.deadline_ms(),
            None,
            "the wheel's stick needs no timer"
        );
    }

    #[test]
    fn the_wheel_closes_when_the_controller_holding_it_goes_away() {
        let mut bench = Bench::new(&dualsense());
        bench.machine.add(OTHER, &xbox());
        bench.send(0, &[key(BTN_MODE, 1)]);
        bench.run_until(400);
        assert!(bench.machine.wheel().is_some());

        bench.machine.remove(OTHER, bench.at(500), &mut bench.out);
        assert!(bench.machine.wheel().is_some(), "another controller left");
        bench.machine.remove(PAD, bench.at(600), &mut bench.out);
        assert_eq!(bench.machine.wheel(), None);
        assert_eq!(bench.machine.controllers(), []);
    }

    #[test]
    fn a_controller_going_away_while_holding_the_ps_button_opens_nothing() {
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[key(BTN_MODE, 1)]);
        bench.machine.remove(PAD, bench.at(100), &mut bench.out);
        assert_eq!(bench.deadline_ms(), None);
    }

    #[test]
    fn a_closed_wheel_stops_following_the_stick_and_the_stick_flicks_again() {
        let mut bench = Bench::new(&xbox());
        bench.send(0, &[key(BTN_MODE, 1)]);
        bench.events();
        bench.run_until(400);
        bench.machine.close_wheel(bench.at(500));
        assert_eq!(bench.machine.wheel(), None);
        bench.send(600, &[abs(ABS_X, xbox_stick(0.9))]);
        assert_eq!(bench.machine.wheel(), None);
        assert_eq!(
            bench.events(),
            [Event::Button {
                button: Button::Right,
                pressed: true
            }]
        );
    }

    #[test]
    fn opening_the_wheel_lets_go_of_the_sticks_d_pad_button() {
        let mut bench = Bench::new(&xbox());
        bench.send(0, &[abs(ABS_X, xbox_stick(0.9)), key(BTN_MODE, 1)]);
        bench.events();
        bench.run_until(400);
        assert_eq!(
            bench.events(),
            [Event::Button {
                button: Button::Right,
                pressed: false
            }]
        );
        assert!(approx(bench.machine.wheel(), 0.9, 0.0));
    }

    #[test]
    fn a_held_d_pad_repeats_its_key_after_350_ms_then_every_80() {
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[key(BTN_DPAD_DOWN, 1)]);
        assert_eq!(
            bench.events(),
            [button(Button::Down, true), Event::Key(Key::Down)]
        );
        assert_eq!(bench.deadline_ms(), Some(350));
        bench.run_until(349);
        assert_eq!(bench.events(), []);
        bench.run_until(350);
        assert_eq!(bench.events(), [Event::Key(Key::Down)]);
        assert_eq!(bench.deadline_ms(), Some(430));
        bench.run_until(590);
        assert_eq!(
            bench.events(),
            [Event::Key(Key::Down); 3],
            "at 430, 510, 590"
        );
        bench.send(600, &[key(BTN_DPAD_DOWN, 0)]);
        assert_eq!(bench.events(), [button(Button::Down, false)]);
        assert_eq!(bench.deadline_ms(), None);
    }

    #[test]
    fn a_hat_moving_across_releases_one_direction_and_presses_the_other() {
        let mut bench = Bench::new(&xbox());
        let event = |button, pressed| Event::Button { button, pressed };
        bench.send(0, &[abs(ABS_HAT0X, -1)]);
        assert_eq!(
            bench.events(),
            [event(Button::Left, true), Event::Key(Key::Left)]
        );
        bench.send(10, &[abs(ABS_HAT0X, 1)]);
        assert_eq!(
            bench.events(),
            [
                event(Button::Left, false),
                event(Button::Right, true),
                Event::Key(Key::Right)
            ]
        );
        bench.send(20, &[abs(ABS_HAT0X, 1), abs(ABS_HAT0Y, 0)]);
        assert_eq!(bench.events(), [], "nothing changed");
        bench.send(30, &[abs(ABS_HAT0X, 0)]);
        assert_eq!(bench.events(), [event(Button::Right, false)]);
        assert_eq!(bench.deadline_ms(), None);
    }

    #[test]
    fn the_left_stick_is_a_d_pad_with_hysteresis() {
        let mut bench = Bench::new(&xbox());
        let event = |button, pressed| Event::Button { button, pressed };
        bench.send(0, &[abs(ABS_X, xbox_stick(0.5))]);
        assert_eq!(bench.events(), []);
        bench.send(10, &[abs(ABS_X, xbox_stick(0.7))]);
        assert_eq!(bench.events(), [event(Button::Right, true)]);
        bench.send(20, &[abs(ABS_X, xbox_stick(0.4))]);
        assert_eq!(bench.events(), [], "still past the release line");
        bench.send(30, &[abs(ABS_X, xbox_stick(0.3))]);
        assert_eq!(bench.events(), [event(Button::Right, false)]);
        // swinging to another direction far out switches
        bench.send(40, &[abs(ABS_X, xbox_stick(0.7))]);
        bench.send(50, &[abs(ABS_Y, xbox_stick(0.9))]);
        assert_eq!(
            bench.events(),
            [
                event(Button::Right, true),
                event(Button::Right, false),
                event(Button::Down, true)
            ]
        );
        // the stick's directions are buttons only: no shell keys, no repeats
        assert_eq!(bench.deadline_ms(), None);
    }

    #[test]
    fn the_d_pad_and_the_stick_holding_one_button_press_it_once() {
        let mut bench = Bench::new(&xbox());
        let event = |pressed| Event::Button {
            button: Button::Down,
            pressed,
        };
        bench.send(0, &[abs(ABS_HAT0Y, 1)]);
        bench.send(10, &[abs(ABS_Y, xbox_stick(0.9))]);
        bench.send(20, &[abs(ABS_HAT0Y, 0)]);
        assert_eq!(bench.events(), [event(true), Event::Key(Key::Down)]);
        bench.send(30, &[abs(ABS_Y, 0)]);
        assert_eq!(bench.events(), [event(false)]);
    }

    #[test]
    fn face_buttons_are_named_by_position_with_xpads_swap() {
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[key(BTN_NORTH, 1), key(BTN_WEST, 1)]);
        assert_eq!(
            bench.events(),
            [button(Button::Triangle, true), button(Button::Square, true)]
        );

        let mut bench = Bench::new(&xbox());
        bench.send(0, &[key(BTN_NORTH, 1), key(BTN_WEST, 1), key(BTN_NORTH, 2)]);
        let xbox = |button| Event::Button {
            button,
            pressed: true,
        };
        assert_eq!(
            bench.events(),
            [xbox(Button::Square), xbox(Button::Triangle)]
        );
    }

    #[test]
    fn hid_steam_swaps_face_buttons_as_xpad_does() {
        let steam = Description {
            driver: "hid-steam".into(),
            vendor: 0x28de,
            ..dualsense()
        };
        let mut bench = Bench::new(&steam);
        bench.send(0, &[key(BTN_NORTH, 1), key(BTN_WEST, 1)]);
        assert_eq!(
            bench.events(),
            [button(Button::Square, true), button(Button::Triangle, true)]
        );
    }

    #[test]
    fn the_layout_is_the_controllers_connected_or_pressed_last() {
        let mut bench = Bench::new(&dualsense());
        assert_eq!(bench.machine.layout(), Layout::PlayStation);
        bench.machine.add(OTHER, &xbox());
        assert_eq!(bench.machine.layout(), Layout::Xbox);
        bench.send(0, &[key(BTN_SOUTH, 1)]);
        assert_eq!(bench.machine.layout(), Layout::PlayStation);
        bench.send_from(OTHER, 10, &[key(BTN_SOUTH, 1)]);
        assert_eq!(bench.machine.layout(), Layout::Xbox);
        // a release isn't a use
        bench.send(20, &[key(BTN_SOUTH, 0)]);
        assert_eq!(bench.machine.layout(), Layout::Xbox);
    }

    #[test]
    fn cross_circle_l1_and_r1_are_shell_keys_on_press() {
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[key(BTN_SOUTH, 1), key(BTN_SOUTH, 0)]);
        assert_eq!(
            bench.events(),
            [
                button(Button::Cross, true),
                Event::Key(Key::Confirm),
                button(Button::Cross, false)
            ]
        );
        bench.send(10, &[key(BTN_EAST, 1), key(BTN_TL, 1), key(BTN_TR, 1)]);
        assert_eq!(
            bench.events(),
            [
                button(Button::Circle, true),
                Event::Key(Key::Back),
                button(Button::L1, true),
                Event::Key(Key::Previous),
                button(Button::R1, true),
                Event::Key(Key::Next)
            ]
        );
        // triangle, square, and the triggers are buttons only
        bench.send(20, &[key(BTN_NORTH, 1), key(BTN_TL2, 1), key(BTN_TR2, 1)]);
        assert!(
            bench
                .events()
                .iter()
                .all(|event| matches!(event, Event::Button { .. }))
        );
        assert_eq!(bench.deadline_ms(), None, "only the D-pad repeats");
    }

    #[test]
    fn analog_triggers_count_as_l2_and_r2_with_hysteresis_where_no_trigger_buttons_exist() {
        let mut bench = Bench::new(&xbox());
        let r2 = |pressed| Event::Button {
            button: Button::R2,
            pressed,
        };
        bench.send(0, &[abs(ABS_RZ, 120)]);
        assert_eq!(bench.events(), [], "0.47 isn't pulled");
        bench.send(10, &[abs(ABS_RZ, 200)]);
        assert_eq!(bench.events(), [r2(true)]);
        bench.send(20, &[abs(ABS_RZ, 100)]);
        assert_eq!(bench.events(), [], "0.39 is still pulled");
        bench.send(30, &[abs(ABS_RZ, 80)]);
        assert_eq!(bench.events(), [r2(false)]);

        // a DualSense's analog triggers are ignored: its trigger buttons count
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[abs(ABS_Z, 255)]);
        assert_eq!(bench.events(), []);
        bench.send(10, &[key(BTN_TL2, 1)]);
        assert_eq!(bench.events(), [button(Button::L2, true)]);
    }

    #[test]
    fn in_desktop_mode_the_triggers_click_wherever_the_keys_go() {
        let mut bench = Bench::new(&dualsense());
        bench.desktop(true);
        bench.send(0, &[key(BTN_TR2, 1), key(BTN_TR2, 0), key(BTN_TL2, 1)]);
        assert_eq!(
            bench.keys_written(),
            [(BTN_LEFT, 1), (BTN_LEFT, 0), (BTN_RIGHT, 1)]
        );

        let mut bench = Bench::new(&xbox());
        bench.desktop(true);
        bench.machine.keys_to(KeysTo::Apps, &mut bench.out);
        bench.send(0, &[abs(ABS_RZ, 255), abs(ABS_Z, 255), abs(ABS_RZ, 0)]);
        assert_eq!(
            bench.keys_written(),
            [(BTN_LEFT, 1), (BTN_RIGHT, 1), (BTN_LEFT, 0)]
        );
        // without desktop mode, nothing is written
        bench.desktop(false);
        bench.written();
        bench.send(10, &[abs(ABS_RZ, 255)]);
        assert_eq!(bench.written(), []);
    }

    #[test]
    fn keys_for_the_applications_go_to_the_virtual_keyboard_and_dont_repeat() {
        let mut bench = Bench::new(&dualsense());
        bench.desktop(true);
        bench.machine.keys_to(KeysTo::Apps, &mut bench.out);
        bench.send(
            0,
            &[key(BTN_DPAD_UP, 1), key(BTN_SOUTH, 1), key(BTN_EAST, 1)],
        );
        assert_eq!(
            bench.keys_written(),
            [(KEY_UP, 1), (KEY_ENTER, 1), (KEY_ESC, 1)]
        );
        assert_eq!(
            bench.events(),
            [
                button(Button::Up, true),
                button(Button::Cross, true),
                button(Button::Circle, true)
            ]
        );
        assert_eq!(bench.deadline_ms(), None, "the compositor repeats them");
        // L1 and R1 are the shell's desktop actions, through their button events only
        bench.send(10, &[key(BTN_TL, 1), key(BTN_TR, 1)]);
        assert_eq!(
            bench.events(),
            [button(Button::L1, true), button(Button::R1, true)]
        );
        assert_eq!(bench.written(), []);
        // keys handed back to the shell are let go of first
        bench.machine.keys_to(KeysTo::Shell, &mut bench.out);
        assert_eq!(
            bench.keys_written(),
            [(KEY_UP, 0), (KEY_ENTER, 0), (KEY_ESC, 0)]
        );
        bench.send(20, &[key(BTN_DPAD_UP, 0), key(BTN_DPAD_DOWN, 1)]);
        assert_eq!(
            bench.events(),
            [
                button(Button::Up, false),
                button(Button::Down, true),
                Event::Key(Key::Down)
            ]
        );
        assert_eq!(bench.written(), []);
    }

    #[test]
    fn keys_go_to_the_shell_without_desktop_mode_whatever_was_asked() {
        let mut bench = Bench::new(&dualsense());
        bench.machine.keys_to(KeysTo::Apps, &mut bench.out);
        bench.send(0, &[key(BTN_DPAD_LEFT, 1)]);
        assert_eq!(
            bench.events(),
            [button(Button::Left, true), Event::Key(Key::Left)]
        );
        assert_eq!(bench.written(), []);
    }

    #[test]
    fn handing_the_keys_to_the_applications_stops_a_repeat() {
        let mut bench = Bench::new(&dualsense());
        bench.desktop(true);
        bench.send(0, &[key(BTN_DPAD_LEFT, 1)]);
        assert_eq!(bench.deadline_ms(), Some(350));
        bench.machine.keys_to(KeysTo::Apps, &mut bench.out);
        assert_eq!(bench.deadline_ms(), None);
        // its release reaches the keyboard as nothing: it was never pressed there
        bench.send(10, &[key(BTN_DPAD_LEFT, 0)]);
        assert_eq!(bench.written(), []);
    }

    #[test]
    fn a_stick_out_moves_the_pointer_120_times_a_second_only_in_desktop_mode() {
        let mut bench = Bench::new(&xbox());
        bench.send(0, &[abs(ABS_X, xbox_stick(1.0))]);
        assert_eq!(bench.deadline_ms(), None, "no pointer without desktop mode");

        bench.desktop(true);
        assert_eq!(
            bench.machine.next_deadline(),
            Some(bench.at(0) + MOTION_TICK)
        );
        bench.run_until(1000);
        let written = bench.written();
        let moved: i32 = written
            .iter()
            .filter(|event| event.kind == EV_REL && event.code == REL_X)
            .map(|event| event.value)
            .sum();
        assert!((2790..=2800).contains(&moved), "{moved} pixels in a second");
        let frames = written
            .iter()
            .filter(|&&event| event == RawEvent::REPORT)
            .count();
        assert!(
            (119..=120).contains(&frames),
            "{frames} motions in a second"
        );

        // inside the dead zone, nothing moves and no timer runs
        bench.send(1000, &[abs(ABS_X, xbox_stick(0.1))]);
        assert_eq!(bench.deadline_ms(), None);
    }

    #[test]
    fn the_pointer_speeds_up_with_the_stick_along_libinputs_default_profile() {
        let factors = [0.0, 35.0, 70.0, 100.0, 400.0, 855.0, 1310.0, 1400.0, 5000.0]
            .map(|speed| (acceleration(speed) * 100.0).round() / 100.0);
        assert_eq!(factors, [0.3, 0.65, 1.0, 1.0, 1.0, 1.5, 2.0, 2.0, 2.0]);

        // a stick 0.45 out is 0.125 of the full speed: 174 px/s, where the profile is flat
        let mut bench = Bench::new(&xbox());
        bench.send(0, &[abs(ABS_X, xbox_stick(0.45))]);
        bench.desktop(true);
        bench.run_until(1000);
        let moved: i32 = bench
            .written()
            .iter()
            .filter(|event| event.kind == EV_REL && event.code == REL_X)
            .map(|event| event.value)
            .sum();
        assert!((170..=178).contains(&moved), "{moved} pixels in a second");
    }

    #[test]
    fn the_right_stick_scrolls_and_the_wheels_left_stick_doesnt_point() {
        let mut bench = Bench::new(&xbox());
        bench.desktop(true);
        bench.send(0, &[key(BTN_MODE, 1)]);
        bench.tick(400);
        assert!(bench.machine.wheel().is_some());
        bench.send(400, &[abs(ABS_X, xbox_stick(1.0))]);
        assert_eq!(bench.deadline_ms(), None, "the stick points at the wheel");

        bench.send(400, &[abs(ABS_RY, xbox_stick(-1.0))]);
        bench.run_until(1400);
        let written = bench.written();
        assert!(
            written
                .iter()
                .all(|event| event.code != REL_X || event.kind != EV_REL)
        );
        let scrolled: i32 = written
            .iter()
            .filter(|event| event.kind == EV_REL && event.code == REL_WHEEL_HI_RES)
            .map(|event| event.value)
            .sum();
        assert!(
            (14 * 120 - 10..=14 * 120).contains(&scrolled),
            "{scrolled} units up in a second"
        );
    }

    #[test]
    fn a_controller_going_away_releases_its_buttons_and_the_pointers() {
        let mut bench = Bench::new(&dualsense());
        bench.desktop(true);
        bench.send(
            0,
            &[key(BTN_SOUTH, 1), key(BTN_TR2, 1), key(BTN_DPAD_LEFT, 1)],
        );
        bench.events();
        bench.written();
        bench.machine.remove(PAD, bench.at(10), &mut bench.out);
        assert_eq!(
            bench.events(),
            [
                button(Button::Left, false),
                button(Button::Cross, false),
                button(Button::R2, false)
            ]
        );
        assert_eq!(bench.keys_written(), [(BTN_LEFT, 0)]);
        assert_eq!(bench.deadline_ms(), None);
    }

    #[test]
    fn dropped_events_let_go_of_everything_until_the_frame_ends() {
        let mut bench = Bench::new(&dualsense());
        bench.send(0, &[key(BTN_DPAD_RIGHT, 1), key(BTN_MODE, 1)]);
        bench.events();
        bench.send(
            10,
            &[
                RawEvent::new(EV_SYN, SYN_DROPPED, 0),
                key(BTN_SOUTH, 1),
                RawEvent::REPORT,
            ],
        );
        assert_eq!(
            bench.events(),
            [button(Button::Right, false), button(Button::Guide, false)]
        );
        assert_eq!(bench.deadline_ms(), None, "no repeat, no wheel");
        bench.send(20, &[key(BTN_SOUTH, 1)]);
        assert_eq!(
            bench.events(),
            [button(Button::Cross, true), Event::Key(Key::Confirm)]
        );
    }

    #[test]
    fn turning_desktop_mode_off_lets_go_of_the_pointer() {
        let mut bench = Bench::new(&dualsense());
        bench.desktop(true);
        bench.send(0, &[key(BTN_TR2, 1)]);
        bench.written();
        bench.desktop(false);
        assert_eq!(bench.keys_written(), [(BTN_LEFT, 0)]);
        assert!(bench.machine.shared.pointer.is_none());
    }

    #[test]
    fn every_button_goes_down_and_up_once_however_many_sources_hold_it() {
        let buttons = [
            Button::Up,
            Button::Down,
            Button::Left,
            Button::Right,
            Button::Cross,
            Button::Circle,
            Button::Triangle,
            Button::Square,
            Button::L1,
            Button::R1,
            Button::L2,
            Button::R2,
            Button::Guide,
            Button::Start,
            Button::Select,
            Button::L3,
            Button::R3,
        ];
        let mut bench = Bench::new(&dualsense());
        let Machine { pads, shared } = &mut bench.machine;
        let pad = pads.first_mut().unwrap();
        for button in buttons {
            shared.press(pad, button, true, &mut bench.out);
            shared.press(pad, button, true, &mut bench.out);
            shared.press(pad, button, false, &mut bench.out);
            shared.press(pad, button, false, &mut bench.out);
        }
        let expected: Vec<Event> = buttons
            .into_iter()
            .flat_map(|button| [self::button(button, true), self::button(button, false)])
            .collect();
        assert_eq!(bench.events(), expected);
        assert!(bench.machine.pads[0].held.is_empty());
    }
}
