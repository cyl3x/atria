//! The drawing model: documents, tools, the pointer's interaction and the properties a scroll
//! steps. Plain code with no runtime; the service feeds it events and reads what changed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_core::definition::Shape;
use kurbo::{Point, Rect};

use crate::document::{Document, Element};
use crate::freehand::Live;
use crate::geometry::{self, Kind, Style};
use crate::options::{MIN_OPACITY, Options};
use crate::stepping::{Scroller, Source, stepped_with_stops};
use crate::tool::{Tool, ToolMap};

/// A middle press that moves further than this many pixels is a drag.
const DRAG_SLOP: f64 = 6.0;
/// A middle press that lasts longer than this is no click.
const CLICK_DURATION: Duration = Duration::from_millis(300);

/// One of the two documents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "SketchCanvas")]
pub enum Canvas {
    /// The annotations over the desktop.
    #[default]
    Desktop,
    /// The annotations on a board that replaces the desktop.
    Board,
}

/// A property of what is drawn that a scroll or a key changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "SketchProperty")]
pub enum Property {
    /// The stroke width, or the eraser's diameter, in logical pixels.
    Size,
    /// How opaque the colour is, 0 to 1.
    Opacity,
    /// How round the corners and ends are, 0 to 1.
    Roundness,
    /// Whether a shape is filled: 1 or 0.
    Fill,
    /// Whether a text has a background: 1 or 0.
    Background,
}

/// What the config draws at the pointer in place of the system cursor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "SketchBrushKind")]
pub enum BrushKind {
    /// Nothing: the system cursor shows, or none is needed.
    #[default]
    None,
    /// The pen's nib: a rounded square of the size.
    Pen,
    /// The eraser's circle of the size.
    Eraser,
}

/// A modifier state of the keyboard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

impl Modifiers {
    fn bits(self) -> u8 {
        u8::from(self.shift) | u8::from(self.alt) << 1 | u8::from(self.control) << 2
    }
}

/// A button of the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Button {
    Left,
    Middle,
    Back,
    Forward,
    Other,
}

/// What happened to a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Down,
    Up,
    Move,
    Cancel,
}

/// How a property was changed by a step, for the feedback a config shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Adjusted {
    pub property: Property,
    pub value: f64,
    /// Whether the value is the tool's default.
    pub default: bool,
}

/// What `cancel` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cancelled {
    /// An interaction was dropped.
    Interaction,
    /// There was nothing to cancel.
    Nothing,
}

/// What the view shows, as the model has it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub tool: Tool,
    pub rgb: [u8; 3],
    pub size: f64,
    pub opacity: f64,
    pub roundness: f64,
    pub filled: bool,
    pub fills: [bool; 3],
    pub canvas: Canvas,
    pub annotated: bool,
    pub cursor: Cursor,
    pub brush: BrushKind,
    pub modifiers: Modifiers,
    pub active: bool,
}

/// The pointer shape over the canvas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Crosshair,
    Hidden,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Props {
    size: f64,
    opacity: f64,
    roundness: f64,
    filled: bool,
}

#[derive(Debug)]
enum Interaction {
    Idle,
    Stroke {
        live: Box<Live>,
        style: Style,
    },
    Shape {
        tool: Tool,
        start: Point,
        current: Point,
    },
    Erasing {
        previous: Point,
    },
}

#[derive(Debug)]
struct Middle {
    origin: Point,
    at: Instant,
    dragging: bool,
}

/// What a raster job draws on top of the document: the stroke or shape in progress.
#[derive(Debug, Clone)]
pub(crate) struct Preview {
    pub kind: Kind,
    pub style: Style,
}

#[derive(Debug, Default)]
struct Documents {
    desktop: Document,
    board: Document,
}

impl Documents {
    #[cfg(test)]
    fn get(&self, canvas: Canvas) -> &Document {
        match canvas {
            Canvas::Desktop => &self.desktop,
            Canvas::Board => &self.board,
        }
    }

    fn get_mut(&mut self, canvas: Canvas) -> &mut Document {
        match canvas {
            Canvas::Desktop => &mut self.desktop,
            Canvas::Board => &mut self.board,
        }
    }
}

/// The two documents and the machine that edits them.
#[derive(Debug)]
pub(crate) struct Model {
    options: Options,
    documents: Documents,
    canvas: Canvas,
    tool: Tool,
    last_non_eraser: Tool,
    props: ToolMap<Props>,
    rgb: [u8; 3],
    override_tool: Option<Tool>,
    interaction: Interaction,
    middle: Option<Middle>,
    modifiers: Modifiers,
    active: bool,
    damage: Vec<Rect>,
    all_damaged: bool,
    scroller: Scroller,
}

impl Model {
    pub(crate) fn new(options: Options) -> Self {
        let props = ToolMap::from_fn(|tool| initial(&options, tool));
        let tool = options.default_tool;
        Self {
            documents: Documents::default(),
            canvas: Canvas::Desktop,
            tool,
            last_non_eraser: if tool == Tool::Eraser {
                Tool::Pen
            } else {
                tool
            },
            props,
            rgb: [0xE8, 0x40, 0x46],
            override_tool: None,
            interaction: Interaction::Idle,
            middle: None,
            modifiers: Modifiers::default(),
            active: false,
            damage: Vec::new(),
            all_damaged: false,
            scroller: Scroller::default(),
            options,
        }
    }

    /// Takes new options: the tools start from their defaults again. What is drawn stays.
    pub(crate) fn set_options(&mut self, options: Options) {
        if options == self.options {
            return;
        }
        self.props = ToolMap::from_fn(|tool| initial(&options, tool));
        self.options = options;
    }

    fn document(&mut self) -> &mut Document {
        self.documents.get_mut(self.canvas)
    }

    fn props(&self, tool: Tool) -> Props {
        *self.props.get(tool)
    }

    fn effective_tool(&self) -> Tool {
        self.override_tool.unwrap_or(self.tool)
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        let props = self.props(self.tool);
        let effective = self.effective_tool();
        let drawing = !matches!(self.interaction, Interaction::Idle);
        let visible = self.options.cursor_visible(effective);
        let custom = matches!(effective, Tool::Pen | Tool::Eraser);
        let cursor = match effective {
            Tool::Text => Cursor::Text,
            _ if !visible && (custom || drawing) => Cursor::Hidden,
            _ => Cursor::Crosshair,
        };
        let brush = match (effective, visible) {
            (Tool::Pen, false) => BrushKind::Pen,
            (Tool::Eraser, false) => BrushKind::Eraser,
            _ => BrushKind::None,
        };
        let shown = self.props(effective);
        Snapshot {
            tool: self.tool,
            rgb: self.rgb,
            size: if brush == BrushKind::None {
                props.size
            } else {
                shown.size
            },
            opacity: self.target_alpha(),
            roundness: props.roundness,
            filled: props.filled,
            fills: [Tool::Triangle, Tool::Rectangle, Tool::Ellipse]
                .map(|tool| self.props(tool).filled),
            canvas: self.canvas,
            annotated: !self.documents.desktop.is_empty(),
            cursor,
            brush,
            modifiers: self.modifiers,
            active: self.active,
        }
    }

    /// The colour alpha of the current target: its opacity, or opaque for a tool without one.
    pub(crate) fn target_alpha(&self) -> f64 {
        if self.tool.has_opacity() {
            self.props(self.tool).opacity
        } else {
            1.0
        }
    }

    // ----- damage and what a job draws

    fn dirty(&mut self, rect: Rect) {
        if rect.is_finite() && !self.all_damaged {
            self.damage.push(rect);
        }
    }

    fn dirty_all(&mut self, rects: impl IntoIterator<Item = Rect>) {
        for rect in rects {
            self.dirty(rect);
        }
    }

    /// The layout rectangles that changed since the last call, `None` when everything did.
    pub(crate) fn take_damage(&mut self) -> Option<Vec<Rect>> {
        let everything = std::mem::take(&mut self.all_damaged);
        let damage = std::mem::take(&mut self.damage);
        (!everything).then_some(damage)
    }

    pub(crate) fn has_damage(&self) -> bool {
        self.all_damaged || !self.damage.is_empty()
    }

    /// Everything on the shown canvas, as a job draws it.
    pub(crate) fn scene(&mut self) -> Arc<[Arc<Element>]> {
        self.document().snapshot()
    }

    /// The stroke or shape in progress.
    pub(crate) fn preview(&self) -> Option<Preview> {
        match &self.interaction {
            Interaction::Stroke { live, style } => Some(Preview {
                kind: Kind::Freehand(live.points().to_vec()),
                style: *style,
            }),
            Interaction::Shape {
                tool,
                start,
                current,
            } => Some(Preview {
                kind: self.shape_kind(*tool, *start, *current),
                style: self.style_of(*tool),
            }),
            _ => None,
        }
    }

    /// Applies the pen samples taken since the last call, once per raster job.
    pub(crate) fn flush(&mut self) {
        let Interaction::Stroke { live, .. } = &mut self.interaction else {
            return;
        };
        if live.flush() {
            let bounds = tail_bounds(live);
            self.dirty(bounds);
        }
    }

    // ----- styles and shapes

    fn style_of(&self, tool: Tool) -> Style {
        let props = self.props(tool);
        Style {
            size: props.size,
            rgb: self.rgb,
            opacity: if tool.has_opacity() {
                props.opacity
            } else {
                1.0
            },
            roundness: props.roundness,
            filled: props.filled,
        }
    }

    fn shape_kind(&self, tool: Tool, start: Point, end: Point) -> Kind {
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;
        match tool {
            Tool::Line | Tool::Arrow => Kind::Segment {
                from: start,
                to: geometry::constrained_endpoint(start, end, shift),
                arrow: tool == Tool::Arrow,
            },
            Tool::Rectangle => {
                let (min, max) = geometry::constrained_box(start, end, shift, alt);
                Kind::Rectangle { min, max }
            }
            Tool::Ellipse => {
                let (min, max) = geometry::constrained_box(start, end, shift, alt);
                Kind::Ellipse {
                    center: min.midpoint(max),
                    radii: (max - min) / 2.0,
                }
            }
            _ => Kind::Triangle(geometry::drawn_triangle(start, end, shift, alt)),
        }
    }

    /// A rectangle that holds a shape dragged between two points, without building it.
    fn shape_reach(&self, tool: Tool, a: Point, b: Point) -> Rect {
        let reach = self.props(tool).size * 6.0 + 32.0;
        Rect::from_points(a, b).inflate(reach, reach)
    }

    // ----- pointer

    pub(crate) fn pointer(
        &mut self,
        action: Action,
        button: Button,
        at: Point,
        modifiers: Modifiers,
        now: Instant,
    ) {
        if !(at.x.is_finite() && at.y.is_finite()) {
            return;
        }
        self.set_modifiers(modifiers);
        match (action, button) {
            (Action::Down, Button::Left) => {
                let tool = self.effective_tool();
                self.begin(tool, at);
            }
            (Action::Down, Button::Middle) => {
                self.middle = Some(Middle {
                    origin: at,
                    at: now,
                    dragging: false,
                });
            }
            (Action::Down, Button::Back) => self.undo(),
            (Action::Down, Button::Forward) => self.redo(),
            (Action::Move, _) => self.moved(at),
            (Action::Up, Button::Left) => self.finish(at),
            (Action::Up, Button::Middle) => self.middle_up(at, now),
            (Action::Cancel, _) => {
                self.cancel_interaction();
            }
            _ => {}
        }
    }

    fn begin(&mut self, tool: Tool, at: Point) {
        if !matches!(self.interaction, Interaction::Idle) {
            return;
        }
        match tool {
            Tool::Pen => {
                let style = self.style_of(Tool::Pen);
                let mut live = Live::begin(at, style.size, style.roundness, self.modifiers.shift);
                live.restyle(style.size, style.roundness);
                let bounds = tail_bounds(&live);
                self.interaction = Interaction::Stroke {
                    live: Box::new(live),
                    style,
                };
                self.dirty(bounds);
            }
            Tool::Eraser => {
                self.erase(at, at);
                self.interaction = Interaction::Erasing { previous: at };
            }
            tool if tool.is_shape() => {
                self.interaction = Interaction::Shape {
                    tool,
                    start: at,
                    current: at,
                };
                let reach = self.shape_reach(tool, at, at);
                self.dirty(reach);
            }
            _ => {}
        }
    }

    fn moved(&mut self, at: Point) {
        if let Some(middle) = &mut self.middle
            && !middle.dragging
            && (at - middle.origin).hypot() > DRAG_SLOP
        {
            middle.dragging = true;
            let origin = middle.origin;
            let tool = if self.tool == Tool::Eraser {
                Tool::Pen
            } else {
                Tool::Eraser
            };
            self.override_tool = Some(tool);
            self.begin(tool, origin);
        }
        match &mut self.interaction {
            Interaction::Stroke { live, .. } => live.sample(at),
            Interaction::Shape {
                tool,
                start,
                current,
            } => {
                let (tool, start, before) = (*tool, *start, *current);
                *current = at;
                let reach = self
                    .shape_reach(tool, start, before)
                    .union(self.shape_reach(tool, start, at));
                self.dirty(reach);
            }
            Interaction::Erasing { previous } => {
                let from = std::mem::replace(previous, at);
                self.erase(from, at);
            }
            Interaction::Idle => {}
        }
    }

    fn middle_up(&mut self, at: Point, now: Instant) {
        let Some(middle) = self.middle.take() else {
            return;
        };
        if middle.dragging {
            self.finish(at);
            self.override_tool = None;
        } else if now.saturating_duration_since(middle.at) <= CLICK_DURATION {
            self.toggle_eraser();
        }
    }

    fn finish(&mut self, at: Point) {
        match std::mem::replace(&mut self.interaction, Interaction::Idle) {
            Interaction::Stroke { mut live, style } => {
                live.sample(at);
                let (size, roundness) = (live.size(), live.roundness());
                let points = live.finish(at);
                let style = Style {
                    size,
                    roundness,
                    ..style
                };
                self.insert(&Kind::Freehand(points), style);
            }
            Interaction::Shape { tool, start, .. } => {
                let kind = self.shape_kind(tool, start, at);
                let style = self.style_of(tool);
                let reach = self.shape_reach(tool, start, at);
                self.dirty(reach);
                self.insert(&kind, style);
            }
            Interaction::Erasing { previous } => self.erase(previous, at),
            Interaction::Idle => {}
        }
    }

    fn insert(&mut self, kind: &Kind, style: Style) {
        if let Some(element) = Element::new(kind, style) {
            let bounds = self.document().insert(element);
            self.dirty(bounds.inflate(2.0, 2.0));
        }
    }

    /// Removes the annotations the eraser's sweep from `a` to `b` touches, as one step.
    fn erase(&mut self, a: Point, b: Point) {
        let radius = self.props(Tool::Eraser).size / 2.0;
        let sweep = Rect::from_points(a, b).inflate(radius, radius);
        let removed = self.document().remove_where(|element| {
            overlaps(element.bounds, sweep)
                && geometry::swept(&element.contours, element.rule, a, b, radius)
        });
        self.dirty_all(removed.into_iter().map(|bounds| bounds.inflate(2.0, 2.0)));
    }

    fn cancel_interaction(&mut self) -> bool {
        self.middle = None;
        self.override_tool = None;
        let had = match &self.interaction {
            Interaction::Idle => false,
            Interaction::Stroke { live, .. } => {
                let bounds = whole_bounds(live.points(), live.size());
                self.dirty(bounds);
                true
            }
            Interaction::Shape {
                tool,
                start,
                current,
            } => {
                let reach = self.shape_reach(*tool, *start, *current);
                self.dirty(reach);
                true
            }
            Interaction::Erasing { .. } => true,
        };
        self.interaction = Interaction::Idle;
        had
    }

    pub(crate) fn cancel(&mut self) -> Cancelled {
        if self.cancel_interaction() {
            Cancelled::Interaction
        } else {
            Cancelled::Nothing
        }
    }

    pub(crate) fn set_modifiers(&mut self, modifiers: Modifiers) {
        if modifiers == self.modifiers {
            return;
        }
        self.modifiers = modifiers;
        let reach = match &mut self.interaction {
            Interaction::Stroke { live, .. } => {
                live.set_snap(modifiers.shift);
                None
            }
            Interaction::Shape {
                tool,
                start,
                current,
            } => Some((*tool, *start, *current)),
            _ => None,
        };
        if let Some((tool, start, current)) = reach {
            let reach = self.shape_reach(tool, start, current);
            self.damage.push(reach);
        }
    }

    // ----- history, canvases, tools

    pub(crate) fn undo(&mut self) {
        self.cancel_interaction();
        if let Some(bounds) = self.document().undo() {
            self.dirty_all(bounds.into_iter().map(|b| b.inflate(2.0, 2.0)));
        }
    }

    pub(crate) fn redo(&mut self) {
        self.cancel_interaction();
        if let Some(bounds) = self.document().redo() {
            self.dirty_all(bounds.into_iter().map(|b| b.inflate(2.0, 2.0)));
        }
    }

    /// Removes everything on `canvas`, as one step of its history.
    pub(crate) fn clear(&mut self, canvas: Canvas) {
        if canvas == self.canvas {
            self.cancel_interaction();
        }
        let bounds = self.documents.get_mut(canvas).clear();
        if canvas == self.canvas {
            self.dirty_all(bounds.into_iter().map(|b| b.inflate(2.0, 2.0)));
        }
    }

    pub(crate) fn set_canvas(&mut self, canvas: Canvas) {
        if canvas == self.canvas {
            return;
        }
        self.cancel_interaction();
        self.canvas = canvas;
        self.damage.clear();
        self.all_damaged = true;
    }

    pub(crate) fn set_tool(&mut self, tool: Tool) {
        if tool == self.tool {
            return;
        }
        self.cancel_interaction();
        if tool != Tool::Eraser {
            self.last_non_eraser = tool;
        }
        self.tool = tool;
    }

    /// The eraser, or back to the tool before it.
    pub(crate) fn toggle_eraser(&mut self) {
        let next = if self.tool == Tool::Eraser {
            self.last_non_eraser
        } else {
            Tool::Eraser
        };
        self.set_tool(next);
    }

    pub(crate) fn set_active(&mut self, active: bool) {
        if active == self.active {
            return;
        }
        self.active = active;
        self.cancel_interaction();
        if active && !self.options.remember_last_tool {
            self.tool = self.options.default_tool;
            self.last_non_eraser = if self.tool == Tool::Eraser {
                Tool::Pen
            } else {
                self.tool
            };
        }
    }

    /// Sets the colour, and the opacity of the tool from its alpha.
    pub(crate) fn set_color(&mut self, rgb: [u8; 3], alpha: f64) {
        self.rgb = rgb;
        if self.tool.has_opacity() {
            let opacity = alpha.clamp(MIN_OPACITY, 1.0);
            self.props.get_mut(self.tool).opacity = opacity;
        }
        self.sync_stroke();
    }

    /// Carries a changed colour or size into the stroke being drawn.
    fn sync_stroke(&mut self) {
        let style = self.style_of(Tool::Pen);
        if let Interaction::Stroke { live, style: drawn } = &mut self.interaction {
            live.restyle(style.size, style.roundness);
            *drawn = Style {
                size: style.size,
                roundness: style.roundness,
                ..style
            };
            let bounds = whole_bounds(live.points(), style.size);
            self.damage.push(bounds);
        }
    }

    // ----- properties

    /// Steps the tool's `property` by `steps`; `None` for a property the tool doesn't have.
    pub(crate) fn step(&mut self, property: Property, steps: i32) -> Option<(Adjusted, bool)> {
        let tool = self.tool;
        let own = self.options.tool(tool);
        let (current, default, increment, range, held) = match property {
            Property::Size if tool.sized() => (
                self.props(tool).size,
                own.size,
                own.size_step,
                own.size_range,
                own.size_stops.clone(),
            ),
            Property::Opacity if tool.has_opacity() => (
                self.props(tool).opacity,
                own.opacity,
                own.opacity_step,
                (MIN_OPACITY, 1.0),
                own.opacity_stops.clone(),
            ),
            Property::Roundness if tool.has_roundness() => (
                self.props(tool).roundness,
                own.roundness,
                own.roundness_step,
                (0.0, 1.0),
                own.roundness_stops.clone(),
            ),
            _ => return None,
        };
        let stepped = stepped_with_stops(current, default, steps, increment, range, &held);
        let slot = self.props.get_mut(tool);
        match property {
            Property::Size => slot.size = stepped.value,
            Property::Opacity => slot.opacity = stepped.value,
            _ => slot.roundness = stepped.value,
        }
        self.sync_stroke();
        Some((
            Adjusted {
                property,
                value: stepped.value,
                default: (stepped.value - default).abs() < 1e-9,
            },
            stepped.hit_stop,
        ))
    }

    /// Whether shapes of the current tool are filled; `None` for a tool that has no fill.
    pub(crate) fn set_filled(&mut self, filled: bool) -> Option<Adjusted> {
        let tool = self.tool;
        if !tool.fills() {
            return None;
        }
        self.props.get_mut(tool).filled = filled;
        Some(Adjusted {
            property: Property::Fill,
            value: f64::from(u8::from(filled)),
            default: filled == self.options.tool(tool).filled,
        })
    }

    /// A scroll event: the property its modifiers name, stepped.
    pub(crate) fn scroll(
        &mut self,
        delta: f64,
        source: Source,
        stopped: bool,
        modifiers: Modifiers,
        now: Instant,
    ) -> Option<Adjusted> {
        self.set_modifiers(modifiers);
        let steps = self
            .scroller
            .steps(delta, source, stopped, modifiers.bits(), now);
        if steps == 0 {
            return None;
        }
        let property = if modifiers.control {
            Property::Opacity
        } else if modifiers.shift {
            Property::Roundness
        } else {
            Property::Size
        };
        let (adjusted, hit_stop) = self.step(property, steps)?;
        if hit_stop {
            self.scroller.block();
        }
        Some(adjusted)
    }

    /// The number of annotations on the shown canvas.
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.documents.get(self.canvas).len()
    }

    #[cfg(test)]
    pub(crate) fn document_ref(&self, canvas: Canvas) -> &Document {
        self.documents.get(canvas)
    }
}

fn initial(options: &Options, tool: Tool) -> Props {
    let own = options.tool(tool);
    Props {
        size: own.size.clamp(own.size_range.0, own.size_range.1),
        opacity: own.opacity.clamp(MIN_OPACITY, 1.0),
        roundness: own.roundness.clamp(0.0, 1.0),
        filled: own.filled,
    }
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x0 <= b.x1 && b.x0 <= a.x1 && a.y0 <= b.y1 && b.y0 <= a.y1
}

/// The damage a stroke's last points make: the end of the line and its cap.
fn tail_bounds(live: &Live) -> Rect {
    whole_bounds(live.points().iter().rev().take(6), live.size())
}

fn whole_bounds<'a>(points: impl IntoIterator<Item = &'a Point>, size: f64) -> Rect {
    let mut bounds = Rect::new(f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for point in points {
        bounds = bounds.union_pt(*point);
    }
    let reach = size * 1.5 + 4.0;
    if bounds.x0 > bounds.x1 {
        return Rect::ZERO;
    }
    bounds.inflate(reach, reach)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mouse {
        model: Model,
        now: Instant,
    }

    impl Mouse {
        fn new() -> Self {
            Self {
                model: Model::new(Options::default()),
                now: Instant::now(),
            }
        }

        fn event(&mut self, action: Action, button: Button, x: f64, y: f64) {
            self.now += Duration::from_millis(5);
            self.model.pointer(
                action,
                button,
                Point::new(x, y),
                Modifiers::default(),
                self.now,
            );
            self.model.flush();
        }

        fn drag(&mut self, tool: Tool, from: (f64, f64), to: (f64, f64)) {
            self.model.set_tool(tool);
            self.event(Action::Down, Button::Left, from.0, from.1);
            self.event(
                Action::Move,
                Button::Other,
                f64::midpoint(from.0, to.0),
                f64::midpoint(from.1, to.1),
            );
            self.event(Action::Move, Button::Other, to.0, to.1);
            self.event(Action::Up, Button::Left, to.0, to.1);
        }
    }

    fn count(mouse: &Mouse) -> usize {
        mouse.model.count()
    }

    #[test]
    fn a_pen_stroke_is_one_annotation_and_undo_and_redo_take_it_back_and_return_it() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Pen, (10.0, 10.0), (200.0, 120.0));
        assert_eq!(count(&mouse), 1);
        assert!(mouse.model.snapshot().annotated);
        mouse.model.undo();
        assert_eq!(count(&mouse), 0);
        assert!(!mouse.model.snapshot().annotated);
        mouse.model.redo();
        assert_eq!(count(&mouse), 1);
    }

    #[test]
    fn a_click_with_the_pen_draws_a_dot() {
        let mut mouse = Mouse::new();
        mouse.event(Action::Down, Button::Left, 30.0, 30.0);
        mouse.event(Action::Up, Button::Left, 30.0, 30.0);
        assert_eq!(count(&mouse), 1);
    }

    #[test]
    fn every_shape_tool_makes_an_annotation_even_a_zero_size_one() {
        for tool in [
            Tool::Line,
            Tool::Arrow,
            Tool::Triangle,
            Tool::Rectangle,
            Tool::Ellipse,
        ] {
            let mut mouse = Mouse::new();
            mouse.drag(tool, (10.0, 10.0), (90.0, 60.0));
            assert_eq!(count(&mouse), 1, "{tool:?}");
        }
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Rectangle, (10.0, 10.0), (10.0, 10.0));
        assert_eq!(
            count(&mouse),
            1,
            "a zero-size rectangle stays an annotation"
        );
    }

    #[test]
    fn the_shift_held_at_the_release_decides_the_shape() {
        let mut mouse = Mouse::new();
        mouse.model.set_tool(Tool::Rectangle);
        mouse.event(Action::Down, Button::Left, 10.0, 10.0);
        mouse.event(Action::Move, Button::Other, 100.0, 50.0);
        mouse.model.set_modifiers(Modifiers {
            shift: true,
            ..Modifiers::default()
        });
        mouse.model.pointer(
            Action::Up,
            Button::Left,
            Point::new(100.0, 50.0),
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            mouse.now,
        );
        let bounds = mouse
            .model
            .document_ref(Canvas::Desktop)
            .elements()
            .first()
            .map(|element| element.bounds);
        assert!(
            bounds.is_some_and(|b| (b.width() - b.height()).abs() < 1e-6),
            "{bounds:?}"
        );
    }

    #[test]
    fn the_eraser_removes_whole_annotations_in_one_step_and_a_hollow_shape_only_on_its_outline() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Rectangle, (10.0, 10.0), (210.0, 110.0));
        mouse.drag(Tool::Line, (300.0, 10.0), (400.0, 10.0));
        mouse.drag(Tool::Eraser, (110.0, 60.0), (115.0, 60.0));
        assert_eq!(
            count(&mouse),
            2,
            "the inside of a hollow rectangle is not hit"
        );
        mouse.model.set_tool(Tool::Eraser);
        mouse.event(Action::Down, Button::Left, 250.0, 200.0);
        mouse.event(Action::Move, Button::Other, 350.0, 10.0);
        mouse.event(Action::Move, Button::Other, 100.0, 10.0);
        mouse.event(Action::Up, Button::Left, 100.0, 10.0);
        assert_eq!(count(&mouse), 0);
        mouse.model.undo();
        assert_eq!(count(&mouse), 1, "a sweep that hit is one step");
    }

    #[test]
    fn a_filled_shape_is_erased_from_inside() {
        let mut mouse = Mouse::new();
        mouse.model.set_tool(Tool::Rectangle);
        mouse.model.set_filled(true);
        mouse.drag(Tool::Rectangle, (10.0, 10.0), (210.0, 110.0));
        mouse.drag(Tool::Eraser, (110.0, 60.0), (112.0, 60.0));
        assert_eq!(count(&mouse), 0);
    }

    #[test]
    fn a_middle_click_toggles_the_eraser_and_a_long_press_does_not() {
        let mut mouse = Mouse::new();
        mouse.model.set_tool(Tool::Line);
        mouse.event(Action::Down, Button::Middle, 5.0, 5.0);
        mouse.event(Action::Up, Button::Middle, 5.0, 5.0);
        assert_eq!(mouse.model.snapshot().tool, Tool::Eraser);
        mouse.event(Action::Down, Button::Middle, 5.0, 5.0);
        mouse.event(Action::Up, Button::Middle, 5.0, 5.0);
        assert_eq!(
            mouse.model.snapshot().tool,
            Tool::Line,
            "back to the tool before it"
        );
        mouse.event(Action::Down, Button::Middle, 5.0, 5.0);
        mouse.now += Duration::from_millis(400);
        mouse.event(Action::Up, Button::Middle, 5.0, 5.0);
        assert_eq!(mouse.model.snapshot().tool, Tool::Line);
    }

    #[test]
    fn a_middle_drag_erases_from_the_press_point_and_leaves_the_tool() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (0.0, 20.0), (100.0, 20.0));
        mouse.model.set_tool(Tool::Pen);
        mouse.event(Action::Down, Button::Middle, 50.0, 20.0);
        mouse.event(Action::Move, Button::Other, 60.0, 60.0);
        mouse.event(Action::Up, Button::Middle, 60.0, 60.0);
        assert_eq!(count(&mouse), 0, "erased from where the press was");
        assert_eq!(mouse.model.snapshot().tool, Tool::Pen);
        let mut eraser = Mouse::new();
        eraser.model.set_tool(Tool::Eraser);
        eraser.event(Action::Down, Button::Middle, 50.0, 20.0);
        eraser.event(Action::Move, Button::Other, 120.0, 60.0);
        eraser.event(Action::Up, Button::Middle, 120.0, 60.0);
        assert_eq!(
            count(&eraser),
            1,
            "with the eraser tool a middle drag draws with the pen"
        );
    }

    #[test]
    fn back_and_forward_undo_and_redo() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (0.0, 20.0), (100.0, 20.0));
        mouse.event(Action::Down, Button::Back, 0.0, 0.0);
        assert_eq!(count(&mouse), 0);
        mouse.event(Action::Down, Button::Forward, 0.0, 0.0);
        assert_eq!(count(&mouse), 1);
        mouse.event(Action::Down, Button::Other, 0.0, 0.0);
        assert_eq!(count(&mouse), 1, "another button does nothing");
    }

    #[test]
    fn cancel_drops_what_is_in_progress_and_then_says_there_is_nothing() {
        let mut mouse = Mouse::new();
        mouse.model.set_tool(Tool::Line);
        mouse.event(Action::Down, Button::Left, 0.0, 0.0);
        mouse.event(Action::Move, Button::Other, 50.0, 50.0);
        assert!(mouse.model.preview().is_some());
        assert_eq!(mouse.model.cancel(), Cancelled::Interaction);
        mouse.event(Action::Up, Button::Left, 50.0, 50.0);
        assert_eq!((count(&mouse), mouse.model.preview().is_none()), (0, true));
        assert_eq!(mouse.model.cancel(), Cancelled::Nothing);
    }

    #[test]
    fn ending_the_session_or_changing_the_tool_drops_the_stroke_and_a_new_one_resets_the_tool() {
        let mut mouse = Mouse::new();
        mouse.model.set_active(true);
        mouse.event(Action::Down, Button::Left, 0.0, 0.0);
        mouse.model.set_active(false);
        assert!(mouse.model.preview().is_none());
        let mut forgetful = Model::new(Options {
            remember_last_tool: false,
            ..Options::default()
        });
        forgetful.set_active(true);
        forgetful.set_tool(Tool::Arrow);
        forgetful.set_active(false);
        forgetful.set_active(true);
        assert_eq!(forgetful.snapshot().tool, Tool::Pen);
        let mut remembering = Model::new(Options::default());
        remembering.set_active(true);
        remembering.set_tool(Tool::Arrow);
        remembering.set_active(false);
        remembering.set_active(true);
        assert_eq!(remembering.snapshot().tool, Tool::Arrow);
    }

    #[test]
    fn the_two_canvases_have_their_own_documents_and_histories() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (0.0, 20.0), (100.0, 20.0));
        mouse.model.set_canvas(Canvas::Board);
        assert_eq!(count(&mouse), 0);
        mouse.drag(Tool::Line, (0.0, 40.0), (100.0, 40.0));
        mouse.model.undo();
        assert_eq!(count(&mouse), 0);
        assert!(
            mouse.model.snapshot().annotated,
            "the desktop document is untouched"
        );
        mouse.model.set_canvas(Canvas::Desktop);
        assert_eq!(count(&mouse), 1);
        mouse.model.clear(Canvas::Desktop);
        assert!(!mouse.model.snapshot().annotated);
        mouse.model.undo();
        assert!(mouse.model.snapshot().annotated, "a clear is one step");
    }

    #[test]
    fn a_wheel_notch_steps_the_size_and_control_and_shift_name_the_others() {
        let mut mouse = Mouse::new();
        let none = Modifiers::default();
        let adjusted = mouse
            .model
            .scroll(-60.0, Source::Wheel, false, none, mouse.now);
        assert_eq!(
            adjusted.map(|a| (a.property, a.value, a.default)),
            Some((Property::Size, 6.0, false))
        );
        mouse.now += Duration::from_secs(1);
        let ctrl = Modifiers {
            control: true,
            ..none
        };
        let adjusted = mouse
            .model
            .scroll(60.0, Source::Wheel, false, ctrl, mouse.now);
        assert_eq!(adjusted.map(|a| a.property), Some(Property::Opacity));
        mouse.now += Duration::from_secs(1);
        let shift = Modifiers {
            shift: true,
            ..none
        };
        let adjusted = mouse
            .model
            .scroll(60.0, Source::Wheel, false, shift, mouse.now);
        assert_eq!(adjusted.map(|a| a.property), Some(Property::Roundness));
    }

    #[test]
    fn the_scroll_stops_at_the_default_until_it_pauses() {
        let mut mouse = Mouse::new();
        let none = Modifiers::default();
        mouse.model.set_tool(Tool::Line);
        let scroll = |mouse: &mut Mouse, delta: f64, ms: u64| {
            mouse.now += Duration::from_millis(ms);
            mouse
                .model
                .scroll(delta, Source::Finger, false, none, mouse.now)
        };
        assert_eq!(scroll(&mut mouse, -30.0, 0).map(|a| a.value), Some(8.0));
        let mut sizes = Vec::new();
        for _ in 0..6 {
            sizes.extend(scroll(&mut mouse, 10.0, 20).map(|a| a.value));
        }
        assert_eq!(
            sizes,
            [7.0, 6.0, 5.0],
            "held at the default while the scroll goes on"
        );
        assert_eq!(
            scroll(&mut mouse, 10.0, 300).map(|a| a.value),
            Some(4.0),
            "a pause releases it"
        );
    }

    #[test]
    fn a_colour_with_an_alpha_sets_the_tools_opacity_and_the_eraser_keeps_none() {
        let mut model = Model::new(Options::default());
        model.set_color([1, 2, 3], 0.5);
        let snapshot = model.snapshot();
        assert_eq!((snapshot.rgb, snapshot.opacity), ([1, 2, 3], 0.5));
        model.set_tool(Tool::Eraser);
        assert_eq!(model.snapshot().opacity, 1.0);
        assert!(model.step(Property::Opacity, 1).is_none());
        assert!(model.step(Property::Roundness, 1).is_none());
    }

    #[test]
    fn the_fill_is_each_shape_tools_own_and_other_tools_have_none() {
        let mut model = Model::new(Options::default());
        assert!(model.set_filled(true).is_none(), "the pen has no fill");
        model.set_tool(Tool::Ellipse);
        let adjusted = model.set_filled(true).expect("an ellipse fills");
        assert_eq!(
            (adjusted.property, adjusted.value, adjusted.default),
            (Property::Fill, 1.0, false)
        );
        assert_eq!(model.snapshot().fills, [false, false, true]);
    }

    #[test]
    fn the_cursor_and_the_brush_follow_the_tool_and_the_options() {
        let mut model = Model::new(Options::default());
        let pen = model.snapshot();
        assert_eq!((pen.cursor, pen.brush), (Cursor::Hidden, BrushKind::Pen));
        model.set_tool(Tool::Rectangle);
        let rectangle = model.snapshot();
        assert_eq!(
            (rectangle.cursor, rectangle.brush),
            (Cursor::Crosshair, BrushKind::None)
        );
        model.set_tool(Tool::Text);
        assert_eq!(model.snapshot().cursor, Cursor::Text);
        let mut shown = Model::new(Options::from_settings(
            &"cursor-visible = true".parse().expect("toml"),
        ));
        assert_eq!(
            (shown.snapshot().cursor, shown.snapshot().brush),
            (Cursor::Crosshair, BrushKind::None)
        );
        shown.set_tool(Tool::Eraser);
        assert_eq!(shown.snapshot().cursor, Cursor::Crosshair);
    }

    #[test]
    fn hostile_points_are_ignored() {
        let mut mouse = Mouse::new();
        mouse.event(Action::Down, Button::Left, f64::NAN, 0.0);
        mouse.event(Action::Move, Button::Other, f64::INFINITY, 0.0);
        mouse.event(Action::Up, Button::Left, 1.0e300, -1.0e300);
        assert_eq!(count(&mouse), 0);
        mouse.drag(Tool::Rectangle, (0.0, 0.0), (1.0e300, 1.0e300));
        assert!(
            mouse
                .model
                .take_damage()
                .is_none_or(|rects| rects.iter().all(Rect::is_finite))
        );
    }
}
