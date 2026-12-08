//! The drawing model: documents, tools, the pointer's interaction and the properties a scroll
//! steps. Plain code with no runtime; the service feeds it events and reads what changed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atria_core::definition::Shape;
use kurbo::{Point, Rect, Vec2};

use crate::document::{Document, Element};
use crate::freehand::Live;
use crate::geometry::{self, Kind, Style};
use crate::options::{MIN_OPACITY, Options};
use crate::select::{self, Handle, Resize};
use crate::stepping::{Scroller, Source, stepped_with_stops};
use crate::text::layout::Fonts;
use crate::text::{self, SharedFonts};
use crate::tool::{Tool, ToolMap};

mod typing;
use typing::{Clicks, Editing};

/// A middle press that moves further than this many pixels is a drag.
const DRAG_SLOP: f64 = 6.0;
/// A middle press that lasts longer than this is no click.
const CLICK_DURATION: Duration = Duration::from_millis(300);

/// The canvas a config that never names one draws on.
pub(crate) const DEFAULT_CANVAS: &str = "desktop";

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
    /// The selection was cleared.
    Selection,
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
    pub canvas: String,
    /// The canvases that have annotations, sorted.
    pub annotated: Vec<String>,
    pub cursor: Cursor,
    pub brush: BrushKind,
    pub modifiers: Modifiers,
    pub active: bool,
    pub selection: Selected,
    /// Whether a text is being edited.
    pub editing_text: bool,
    /// The caret of the edit; empty while a range is selected.
    pub caret: Rect,
    /// The selected range of the edit, a rectangle per line.
    pub highlight: Vec<Rect>,
}

/// What the config draws of the selection, in layout space.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selected {
    /// Whether to draw it: nothing is selected, or a handle is being dragged.
    pub visible: bool,
    pub rect: Rect,
    /// Whether the rectangle is drawn; the kinds with dots for handles have none.
    pub outline: bool,
    pub handles: Vec<Point>,
}

/// The pointer shape over the canvas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Crosshair,
    Hidden,
    Text,
    Move,
    NwseResize,
    NeswResize,
    NsResize,
    EwResize,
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
    /// The selected elements follow the pointer.
    Moving {
        /// The elements as they were, by their index in the document.
        originals: Vec<(usize, Arc<Element>)>,
        start: Point,
        current: Point,
        /// The offset the document shows.
        applied: Vec2,
        /// The union of the originals' bounds.
        bounds: Rect,
    },
    /// A handle of the selected element is dragged.
    Resizing {
        resize: Resize,
        index: usize,
        current: Point,
        /// What the pointer and the modifiers make now, and what the document shows.
        kind: Kind,
        shown: Kind,
        /// Where either was drawn, for the damage.
        reach: Rect,
    },
    /// A text is typed.
    Editing(Box<Editing>),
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

/// The documents by canvas name. The edited one is held apart, so the pointer's events reach it
/// without a lookup.
#[derive(Debug)]
struct Documents {
    name: String,
    edited: Document,
    others: HashMap<String, Document>,
}

impl Documents {
    fn new() -> Self {
        Self {
            name: DEFAULT_CANVAS.to_owned(),
            edited: Document::default(),
            others: HashMap::new(),
        }
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn edited(&self) -> &Document {
        &self.edited
    }

    fn edited_mut(&mut self) -> &mut Document {
        &mut self.edited
    }

    #[cfg(test)]
    fn get(&self, canvas: &str) -> Option<&Document> {
        if canvas == self.name {
            Some(&self.edited)
        } else {
            self.others.get(canvas)
        }
    }

    fn get_mut(&mut self, canvas: &str) -> Option<&mut Document> {
        if canvas == self.name {
            Some(&mut self.edited)
        } else {
            self.others.get_mut(canvas)
        }
    }

    /// Edits `canvas`; the one left keeps its document unless it never had one.
    fn switch(&mut self, canvas: &str) {
        if canvas == self.name {
            return;
        }
        let next = self.others.remove(canvas).unwrap_or_default();
        let left = std::mem::replace(&mut self.edited, next);
        let name = std::mem::replace(&mut self.name, canvas.to_owned());
        if !left.is_pristine() {
            self.others.insert(name, left);
        }
    }

    /// Drops the document of `canvas`, its history too; the edited canvas starts afresh.
    fn discard(&mut self, canvas: &str) -> Vec<Rect> {
        if canvas == self.name {
            let bounds = self.edited.clear();
            self.edited = Document::default();
            bounds
        } else {
            self.others
                .remove(canvas)
                .map_or_else(Vec::new, |mut document| document.clear())
        }
    }

    /// The names of the documents with annotations, sorted.
    fn annotated(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .others
            .iter()
            .filter(|(_, document)| !document.is_empty())
            .map(|(name, _)| name.clone())
            .collect();
        if !self.edited.is_empty() {
            names.push(self.name.clone());
        }
        names.sort_unstable();
        names
    }
}

/// Notes `rect` as changed on `canvas`.
fn note(damage: &mut HashMap<String, Vec<Rect>>, canvas: &str, rect: Rect) {
    if !rect.is_finite() {
        return;
    }
    match damage.get_mut(canvas) {
        Some(rects) => rects.push(rect),
        None => {
            damage.insert(canvas.to_owned(), vec![rect]);
        }
    }
}

/// The documents and the machine that edits them.
#[derive(Debug)]
pub(crate) struct Model {
    options: Options,
    documents: Documents,
    tool: Tool,
    last_non_eraser: Tool,
    props: ToolMap<Props>,
    rgb: [u8; 3],
    override_tool: Option<Tool>,
    interaction: Interaction,
    middle: Option<Middle>,
    modifiers: Modifiers,
    active: bool,
    /// The ids of the selected elements of the edited canvas, ascending, and their bounds.
    selection: Vec<u64>,
    selected_bounds: Rect,
    hover: Option<Point>,
    /// What changed on each canvas since its tiles were last drawn.
    damage: HashMap<String, Vec<Rect>>,
    scroller: Scroller,
    fonts: SharedFonts,
    clicks: Clicks,
    /// The count of the left press being handled.
    click: u8,
}

impl Model {
    pub(crate) fn new(options: Options) -> Self {
        let props = ToolMap::from_fn(|tool| initial(&options, tool));
        let tool = options.default_tool;
        Self {
            documents: Documents::new(),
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
            selection: Vec::new(),
            selected_bounds: Rect::ZERO,
            hover: None,
            damage: HashMap::new(),
            scroller: Scroller::default(),
            fonts: Arc::new(Mutex::new(Fonts::new(options.font.clone()))),
            clicks: Clicks::default(),
            click: 1,
            options,
        }
    }

    /// Takes new options: the tools start from their defaults again. What is drawn stays.
    pub(crate) fn set_options(&mut self, options: Options) {
        if options == self.options {
            return;
        }
        self.props = ToolMap::from_fn(|tool| initial(&options, tool));
        text::lock(&self.fonts).set_spec(options.font.clone());
        self.options = options;
    }

    fn document(&mut self) -> &mut Document {
        self.documents.edited_mut()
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
            Tool::Select => self.select_cursor(),
            _ if !visible && (custom || drawing) => Cursor::Hidden,
            _ => Cursor::Crosshair,
        };
        let brush = match (effective, visible) {
            (Tool::Pen, false) => BrushKind::Pen,
            (Tool::Eraser, false) => BrushKind::Eraser,
            _ => BrushKind::None,
        };
        let shown = self.props(effective);
        let edit = self.edit_style();
        let (caret, highlight) = self.edit_view();
        Snapshot {
            tool: self.tool,
            rgb: edit.map_or(self.rgb, |style| style.rgb),
            size: match edit {
                Some(style) => style.size,
                None if brush == BrushKind::None => props.size,
                None => shown.size,
            },
            opacity: edit.map_or_else(|| self.target_alpha(), |style| style.opacity),
            roundness: edit.map_or(props.roundness, |style| style.roundness),
            filled: edit.map_or(props.filled, |style| style.filled),
            fills: [Tool::Triangle, Tool::Rectangle, Tool::Ellipse]
                .map(|tool| self.props(tool).filled),
            canvas: self.documents.name().to_owned(),
            annotated: self.documents.annotated(),
            cursor,
            brush,
            modifiers: self.modifiers,
            active: self.active,
            selection: self.selected(),
            editing_text: edit.is_some(),
            caret,
            highlight,
        }
    }

    fn selected_element(&self) -> Option<&Arc<Element>> {
        match self.selection.as_slice() {
            [id] => self.documents.edited().get(*id),
            _ => None,
        }
    }

    /// The selection as the config draws it, following a live move.
    fn selected(&self) -> Selected {
        if self.selection.is_empty() {
            return Selected::default();
        }
        let (offset, visible, idle) = match &self.interaction {
            Interaction::Idle => (Vec2::ZERO, true, true),
            Interaction::Moving { start, current, .. } => (*current - *start, true, false),
            _ => (Vec2::ZERO, false, false),
        };
        let element = self.selected_element();
        Selected {
            visible,
            rect: (self.selected_bounds + offset).inflate(select::OUTLINE_GAP, select::OUTLINE_GAP),
            outline: element.is_none_or(|e| select::dots(e).is_empty()),
            handles: element
                .filter(|_| idle)
                .map(|e| select::dots(e))
                .unwrap_or_default(),
        }
    }

    fn select_cursor(&self) -> Cursor {
        match &self.interaction {
            Interaction::Moving { .. } => Cursor::Move,
            Interaction::Resizing { resize, .. } => handle_cursor(resize.handle),
            Interaction::Idle => {
                let (Some(point), Some(element)) = (self.hover, self.selected_element()) else {
                    return Cursor::Crosshair;
                };
                if let Some(handle) = select::handle_at(element, point) {
                    handle_cursor(handle)
                } else if select::hit(element, point) {
                    Cursor::Move
                } else {
                    Cursor::Crosshair
                }
            }
            _ => Cursor::Crosshair,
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
        note(&mut self.damage, self.documents.name(), rect);
    }

    fn dirty_all(&mut self, rects: impl IntoIterator<Item = Rect>) {
        for rect in rects {
            self.dirty(rect);
        }
    }

    /// The layout rectangles that changed on each canvas since the last call.
    pub(crate) fn take_damage(&mut self) -> HashMap<String, Vec<Rect>> {
        std::mem::take(&mut self.damage)
    }

    pub(crate) fn has_damage(&self, canvas: &str) -> bool {
        self.damage
            .get(canvas)
            .is_some_and(|rects| !rects.is_empty())
    }

    /// Forgets the damage of the canvases `keep` refuses: nothing draws them.
    pub(crate) fn retain_damage(&mut self, keep: impl Fn(&str) -> bool) {
        self.damage.retain(|canvas, _| keep(canvas));
    }

    /// The name of the edited canvas.
    pub(crate) fn canvas(&self) -> &str {
        self.documents.name()
    }

    /// Everything on `canvas`, as a job draws it; nothing for a name no document has.
    pub(crate) fn scene(&mut self, canvas: &str) -> Arc<[Arc<Element>]> {
        self.documents
            .get_mut(canvas)
            .map_or_else(|| Arc::from([]), Document::snapshot)
    }

    /// The stroke or shape in progress.
    pub(crate) fn preview(&self) -> Option<Preview> {
        match &self.interaction {
            Interaction::Stroke { live, style } => Some(Preview {
                kind: Kind::Freehand(live.drawn()),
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

    /// Applies the moves and resizes of the selection since the last call to the document,
    /// whenever a raster job may start.
    pub(crate) fn flush(&mut self) {
        let document = self.documents.edited_mut();
        match &mut self.interaction {
            Interaction::Moving {
                originals,
                start,
                current,
                applied,
                ..
            } => {
                let offset = *current - *start;
                if offset != *applied {
                    *applied = offset;
                    for (at, original) in originals.iter() {
                        let kind = original.kind.translated(offset);
                        if let Some(moved) = original.with_kind(&kind) {
                            document.replace(*at, Arc::new(moved));
                        }
                    }
                }
            }
            Interaction::Resizing {
                resize,
                index,
                kind,
                shown,
                ..
            } if kind != shown => {
                if let Some(made) = resize.original.with_kind(kind) {
                    document.replace(*index, Arc::new(made));
                }
                shown.clone_from(kind);
            }
            _ => {}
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

    /// A rectangle that holds the shape dragged between two points as the modifiers draw it: a
    /// triangle's corners and a centred shape reach past the two points.
    fn shape_reach(&self, tool: Tool, a: Point, b: Point) -> Rect {
        reach_of(&self.shape_kind(tool, a, b), self.props(tool).size)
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
        self.hover = Some(at);
        match (action, button) {
            (Action::Down, Button::Left) => {
                let tool = self.effective_tool();
                self.click = self
                    .clicks
                    .press(at, now, !(modifiers.shift || modifiers.control));
                if self.editing() {
                    self.edit_press(at, tool, self.click);
                } else {
                    self.begin(tool, at);
                }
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
            Tool::Select => self.select_press(at),
            Tool::Text => self.begin_text(at),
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
            Interaction::Stroke { live, .. } => {
                let (before, tip) = (tail_bounds(live), live.tip());
                if live.sample(at) || live.tip() != tip {
                    let bounds = before.union(tail_bounds(live));
                    self.dirty(bounds);
                }
            }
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
            Interaction::Moving {
                start,
                current,
                bounds,
                ..
            } => {
                let (start, bounds) = (*start, *bounds);
                let before = *current - start;
                *current = at;
                let reach = (bounds + before).union(bounds + (at - start));
                self.dirty(reach.inflate(2.0, 2.0));
            }
            Interaction::Resizing { .. } => self.resize_to(Some(at)),
            Interaction::Editing(_) => {
                self.edit_moved(at);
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
                self.dirty(drawn_bounds(&live, live.size()));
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
            Interaction::Shape {
                tool,
                start,
                current,
            } => {
                let kind = self.shape_kind(tool, start, at);
                let style = self.style_of(tool);
                let reach = self
                    .shape_reach(tool, start, current)
                    .union(self.shape_reach(tool, start, at));
                self.dirty(reach);
                self.insert(&kind, style);
            }
            Interaction::Erasing { previous } => self.erase(previous, at),
            Interaction::Moving {
                originals,
                start,
                current,
                bounds,
                ..
            } => self.finish_move(&originals, start, current, bounds, at),
            Interaction::Resizing {
                mut resize,
                index,
                reach,
                ..
            } => {
                let kind = resize.kind(at, self.modifiers.shift, self.modifiers.alt);
                self.finish_resize(&resize.original, index, &kind, reach);
            }
            Interaction::Editing(edit) => {
                self.interaction = Interaction::Editing(edit);
                self.edit_released();
            }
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
        if !removed.is_empty() {
            self.refresh_selection();
        }
        self.dirty_all(removed.into_iter().map(|bounds| bounds.inflate(2.0, 2.0)));
    }

    fn cancel_interaction(&mut self) -> bool {
        self.middle = None;
        self.override_tool = None;
        if matches!(self.interaction, Interaction::Editing(_)) {
            if let Interaction::Editing(edit) =
                std::mem::replace(&mut self.interaction, Interaction::Idle)
            {
                self.discard_edit(&edit);
            }
            return true;
        }
        let had = match &self.interaction {
            Interaction::Idle | Interaction::Editing(_) => false,
            Interaction::Stroke { live, .. } => {
                let bounds = drawn_bounds(live, live.size());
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
            Interaction::Moving {
                originals,
                start,
                current,
                bounds,
                ..
            } => {
                let reach = (*bounds).union(*bounds + (*current - *start));
                let document = self.documents.edited_mut();
                for (at, original) in originals {
                    document.replace(*at, Arc::clone(original));
                }
                self.dirty(reach.inflate(2.0, 2.0));
                true
            }
            Interaction::Resizing {
                resize,
                index,
                reach,
                ..
            } => {
                let reach = (*reach).union(resize.original.bounds);
                self.documents
                    .edited_mut()
                    .replace(*index, Arc::clone(&resize.original));
                self.dirty(reach.inflate(2.0, 2.0));
                true
            }
        };
        self.interaction = Interaction::Idle;
        had
    }

    pub(crate) fn cancel(&mut self) -> Cancelled {
        if self.cancel_interaction() {
            Cancelled::Interaction
        } else if !self.selection.is_empty() {
            self.clear_selection();
            Cancelled::Selection
        } else {
            Cancelled::Nothing
        }
    }

    pub(crate) fn set_modifiers(&mut self, modifiers: Modifiers) {
        if modifiers == self.modifiers {
            return;
        }
        let shape = match &self.interaction {
            Interaction::Shape {
                tool,
                start,
                current,
            } => Some((*tool, *start, *current)),
            _ => None,
        };
        let before = shape.map(|(tool, start, current)| self.shape_reach(tool, start, current));
        self.modifiers = modifiers;
        if matches!(self.interaction, Interaction::Resizing { .. }) {
            self.resize_to(None);
        }
        if let Interaction::Stroke { live, .. } = &mut self.interaction {
            live.set_snap(modifiers.shift);
        }
        if let (Some((tool, start, current)), Some(before)) = (shape, before) {
            let after = self.shape_reach(tool, start, current);
            self.dirty(before.union(after));
        }
    }

    // ----- history, canvases, tools

    pub(crate) fn undo(&mut self) {
        if self.editing() {
            return;
        }
        self.cancel_interaction();
        self.clear_selection();
        if let Some(bounds) = self.document().undo() {
            self.dirty_all(bounds.into_iter().map(|b| b.inflate(2.0, 2.0)));
        }
    }

    pub(crate) fn redo(&mut self) {
        if self.editing() {
            return;
        }
        self.cancel_interaction();
        self.clear_selection();
        if let Some(bounds) = self.document().redo() {
            self.dirty_all(bounds.into_iter().map(|b| b.inflate(2.0, 2.0)));
        }
    }

    /// Removes everything on `canvas`, as one step of its history; a name no document has stays
    /// without one.
    pub(crate) fn clear(&mut self, canvas: &str) {
        if canvas == self.documents.name() {
            self.commit_edit();
            self.cancel_interaction();
            self.clear_selection();
        }
        let Some(document) = self.documents.get_mut(canvas) else {
            return;
        };
        let bounds = document.clear();
        self.damaged(canvas, bounds);
    }

    /// Drops `canvas` with its history. The edited canvas loses its typed text and what is in
    /// progress, and is empty after.
    pub(crate) fn discard(&mut self, canvas: &str) {
        if canvas == self.documents.name() {
            self.cancel_interaction();
            self.clear_selection();
        }
        let bounds = self.documents.discard(canvas);
        self.damaged(canvas, bounds);
    }

    fn damaged(&mut self, canvas: &str, bounds: Vec<Rect>) {
        for bounds in bounds {
            note(&mut self.damage, canvas, bounds.inflate(2.0, 2.0));
        }
    }

    /// Edits `canvas`. What the old one had in progress ends there, and it is damaged for it.
    pub(crate) fn set_canvas(&mut self, canvas: &str) {
        if canvas == self.documents.name() {
            return;
        }
        self.commit_edit();
        self.cancel_interaction();
        self.clear_selection();
        self.documents.switch(canvas);
    }

    pub(crate) fn set_tool(&mut self, tool: Tool) {
        if tool == self.tool {
            return;
        }
        self.commit_edit();
        self.cancel_interaction();
        self.clear_selection();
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
        if !active {
            self.commit_edit();
        }
        self.cancel_interaction();
        if !active {
            self.clear_selection();
        }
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
        self.redrawing_shape(|model| model.colour(rgb, alpha));
    }

    fn colour(&mut self, rgb: [u8; 3], alpha: f64) {
        self.rgb = rgb;
        let opacity = alpha.clamp(MIN_OPACITY, 1.0);
        if self.tool.has_opacity() {
            self.props.get_mut(self.tool).opacity = opacity;
        }
        self.colour_edit(rgb, opacity);
        let ids = std::mem::take(&mut self.selection);
        let bounds = self.documents.edited_mut().restyle(&ids, |element| {
            Some(Style {
                rgb,
                opacity,
                ..element.style
            })
        });
        self.selection = ids;
        self.changed(bounds);
        self.sync_stroke();
    }

    /// Where the shape being dragged reaches with the current properties.
    fn drawing_reach(&self) -> Option<Rect> {
        match &self.interaction {
            Interaction::Shape {
                tool,
                start,
                current,
            } => Some(self.shape_reach(*tool, *start, *current)),
            _ => None,
        }
    }

    /// Redraws the shape being dragged after `change` altered the properties it is drawn with.
    fn redrawing_shape(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.drawing_reach();
        change(self);
        if let Some(before) = before
            && let Some(after) = self.drawing_reach()
        {
            self.dirty(before.union(after));
        }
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
            let bounds = drawn_bounds(live, style.size);
            note(&mut self.damage, self.documents.name(), bounds);
        }
    }

    // ----- properties

    /// Steps the tool's `property` by `steps`; `None` for a property the tool doesn't have.
    pub(crate) fn step(&mut self, property: Property, steps: i32) -> Option<(Adjusted, bool)> {
        if self.editing() {
            return self.step_edit(property, steps);
        }
        if !self.selection.is_empty() {
            return self.step_selection(property, steps);
        }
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
        self.redrawing_shape(|model| {
            let slot = model.props.get_mut(tool);
            match property {
                Property::Size => slot.size = stepped.value,
                Property::Opacity => slot.opacity = stepped.value,
                _ => slot.roundness = stepped.value,
            }
        });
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

    /// Steps `property` of every selected element from its own value, as one step of the history.
    fn step_selection(&mut self, property: Property, steps: i32) -> Option<(Adjusted, bool)> {
        let options = &self.options;
        let mut first = None;
        let mut hit_stop = false;
        let ids = std::mem::take(&mut self.selection);
        let bounds = self.documents.edited_mut().restyle(&ids, |element| {
            let (style, adjusted, stopped) = restep(
                options,
                tool_of(&element.kind),
                element.style,
                property,
                steps,
            )?;
            hit_stop |= stopped;
            first.get_or_insert(adjusted);
            Some(style)
        });
        self.selection = ids;
        self.changed(bounds);
        first.map(|adjusted| (adjusted, hit_stop))
    }

    /// Whether shapes of the current tool, or the selected shapes, are filled; `None` when
    /// there is no shape that has a fill.
    pub(crate) fn set_filled(&mut self, filled: bool) -> Option<Adjusted> {
        if self.editing() {
            return self.fill_edit(filled);
        }
        if !self.selection.is_empty() {
            return self.fill_selection(filled);
        }
        let tool = self.tool;
        if !(tool.fills() || tool == Tool::Text) {
            return None;
        }
        self.redrawing_shape(|model| model.props.get_mut(tool).filled = filled);
        Some(Adjusted {
            property: fill_property(tool),
            value: f64::from(u8::from(filled)),
            default: filled == self.options.tool(tool).filled,
        })
    }

    fn fill_selection(&mut self, filled: bool) -> Option<Adjusted> {
        let options = &self.options;
        let mut default = None;
        let mut property = None;
        let ids = std::mem::take(&mut self.selection);
        let bounds = self.documents.edited_mut().restyle(&ids, |element| {
            let tool = tool_of(&element.kind);
            if !(tool.fills() || tool == Tool::Text) {
                return None;
            }
            property.get_or_insert(fill_property(tool));
            default.get_or_insert(filled == options.tool(tool).filled);
            Some(Style {
                filled,
                ..element.style
            })
        });
        self.selection = ids;
        self.changed(bounds);
        default.zip(property).map(|(default, property)| Adjusted {
            property,
            value: f64::from(u8::from(filled)),
            default,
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

    // ----- selection

    fn clear_selection(&mut self) {
        self.selection.clear();
        self.selected_bounds = Rect::ZERO;
    }

    /// Drops the ids that are gone and takes the bounds of the rest.
    fn refresh_selection(&mut self) {
        let document = self.documents.edited();
        self.selection.retain(|id| document.get(*id).is_some());
        self.selected_bounds = self
            .selection
            .iter()
            .filter_map(|id| document.get(*id))
            .map(|element| element.bounds)
            .reduce(|a, b| a.union(b))
            .unwrap_or(Rect::ZERO);
    }

    /// Notes the damage of a change to the selected elements.
    fn changed(&mut self, bounds: Vec<Rect>) {
        if !bounds.is_empty() {
            self.dirty_all(bounds.into_iter().map(|b| b.inflate(2.0, 2.0)));
            self.refresh_selection();
        }
    }

    fn select(&mut self, ids: Vec<u64>) {
        self.selection = ids;
        self.refresh_selection();
    }

    /// The topmost element a point hits.
    fn hit_test(&self, at: Point) -> Option<u64> {
        self.documents
            .edited()
            .elements()
            .iter()
            .rev()
            .find(|element| select::hit(element, at))
            .map(|element| element.id)
    }

    /// A press with the select tool: a handle of the only selected element, else an element to
    /// select and move.
    fn select_press(&mut self, at: Point) {
        let control = self.modifiers.control;
        if !control
            && let Some(element) = self.selected_element().cloned()
            && let Some(handle) = select::handle_at(&element, at)
            && let Some(index) = self.documents.edited().index_of(element.id)
        {
            let reach = reach_of(&element.kind, element.style.size);
            self.interaction = Interaction::Resizing {
                kind: element.kind.clone(),
                shown: element.kind.clone(),
                resize: Resize::new(element, handle, at),
                index,
                current: at,
                reach,
            };
            return;
        }
        let hit = self.hit_test(at);
        if control {
            if let Some(id) = hit {
                let mut ids = self.selection.clone();
                match ids.binary_search(&id) {
                    Ok(place) => {
                        ids.remove(place);
                    }
                    Err(place) => ids.insert(place, id),
                }
                self.select(ids);
            }
            return;
        }
        let Some(id) = hit else {
            self.clear_selection();
            return;
        };
        if !self.selection.contains(&id) {
            self.select(vec![id]);
        }
        if self.click == 2 && self.selection == [id] && self.edit_existing(id) {
            return;
        }
        let document = self.documents.edited();
        let originals: Vec<(usize, Arc<Element>)> = self
            .selection
            .iter()
            .filter_map(|id| {
                let index = document.index_of(*id)?;
                Some((index, Arc::clone(document.elements().get(index)?)))
            })
            .collect();
        self.interaction = Interaction::Moving {
            originals,
            start: at,
            current: at,
            applied: Vec2::ZERO,
            bounds: self.selected_bounds,
        };
    }

    /// The resize's kind from the pointer and the modifiers, with the damage it makes.
    fn resize_to(&mut self, at: Option<Point>) {
        let Interaction::Resizing {
            resize,
            current,
            kind,
            reach,
            ..
        } = &mut self.interaction
        else {
            return;
        };
        if let Some(at) = at {
            *current = at;
        }
        *kind = resize.kind(*current, self.modifiers.shift, self.modifiers.alt);
        let now = reach_of(kind, resize.original.style.size);
        let damage = reach.union(now);
        *reach = now;
        self.dirty(damage);
    }

    fn finish_move(
        &mut self,
        originals: &[(usize, Arc<Element>)],
        start: Point,
        current: Point,
        bounds: Rect,
        at: Point,
    ) {
        let delta = at - start;
        let reach = bounds
            .union(bounds + (current - start))
            .union(bounds + delta);
        let document = self.documents.edited_mut();
        let mut previous = Vec::with_capacity(originals.len());
        for (index, original) in originals {
            let moved = original
                .with_kind(&original.kind.translated(delta))
                .filter(|_| delta.hypot() > 0.0);
            match moved {
                Some(moved) => {
                    document.replace(*index, Arc::new(moved));
                    previous.push((*index, Arc::clone(original)));
                }
                None => document.replace(*index, Arc::clone(original)),
            }
        }
        document.record_update(previous);
        self.dirty(reach.inflate(2.0, 2.0));
        self.refresh_selection();
    }

    fn finish_resize(&mut self, original: &Arc<Element>, index: usize, kind: &Kind, reach: Rect) {
        let made = original
            .with_kind(kind)
            .filter(|_| *kind != original.kind)
            .map(Arc::new);
        let document = self.documents.edited_mut();
        let shown = if let Some(made) = made {
            let bounds = made.bounds;
            document.replace(index, made);
            document.record_update(vec![(index, Arc::clone(original))]);
            bounds
        } else {
            document.replace(index, Arc::clone(original));
            original.bounds
        };
        self.dirty(reach.union(shown).union(original.bounds).inflate(2.0, 2.0));
        self.refresh_selection();
    }

    /// Selects every element and switches to the select tool; nothing without elements.
    pub(crate) fn select_all(&mut self) {
        self.cancel_interaction();
        let ids: Vec<u64> = self
            .documents
            .edited()
            .elements()
            .iter()
            .map(|element| element.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        self.set_tool(Tool::Select);
        self.select(ids);
    }

    /// Removes the selected elements, as one step.
    pub(crate) fn delete_selection(&mut self) {
        self.cancel_interaction();
        if self.selection.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.selection);
        let removed = self
            .document()
            .remove_where(|element| ids.binary_search(&element.id).is_ok());
        self.dirty_all(removed.into_iter().map(|b| b.inflate(2.0, 2.0)));
        self.clear_selection();
    }

    /// The number of annotations on the shown canvas.
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.documents.edited().len()
    }

    #[cfg(test)]
    pub(crate) fn document_ref(&self, canvas: &str) -> &Document {
        self.documents.get(canvas).expect("a document")
    }
}

/// `style` with `property` stepped by `steps` from its own value, under the options of the tool
/// that makes it; `None` for a property the tool doesn't have.
fn restep(
    options: &Options,
    tool: Tool,
    mut style: Style,
    property: Property,
    steps: i32,
) -> Option<(Style, Adjusted, bool)> {
    let own = options.tool(tool);
    let (current, default, increment, range, held) = match property {
        Property::Size => (
            style.size,
            own.size,
            own.size_step,
            own.size_range,
            &own.size_stops,
        ),
        Property::Opacity => (
            style.opacity,
            own.opacity,
            own.opacity_step,
            (MIN_OPACITY, 1.0),
            &own.opacity_stops,
        ),
        Property::Roundness if tool.has_roundness() => (
            style.roundness,
            own.roundness,
            own.roundness_step,
            (0.0, 1.0),
            &own.roundness_stops,
        ),
        _ => return None,
    };
    let stepped = stepped_with_stops(current, default, steps, increment, range, held);
    match property {
        Property::Size => style.size = stepped.value,
        Property::Opacity => style.opacity = stepped.value,
        _ => style.roundness = stepped.value,
    }
    let adjusted = Adjusted {
        property,
        value: stepped.value,
        default: (stepped.value - default).abs() < 1e-9,
    };
    Some((style, adjusted, stepped.hit_stop))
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

/// What a toggle of the fill is called for `tool`.
fn fill_property(tool: Tool) -> Property {
    if tool == Tool::Text {
        Property::Background
    } else {
        Property::Fill
    }
}

fn handle_cursor(handle: Handle) -> Cursor {
    match handle {
        Handle::Outline {
            x: Some(x),
            y: Some(y),
        } => {
            if x == y {
                Cursor::NwseResize
            } else {
                Cursor::NeswResize
            }
        }
        Handle::Outline { x: Some(_), .. } => Cursor::EwResize,
        Handle::Outline { y: Some(_), .. } => Cursor::NsResize,
        _ => Cursor::Crosshair,
    }
}

/// The tool that makes an element of `kind`.
fn tool_of(kind: &Kind) -> Tool {
    match kind {
        Kind::Freehand(_) => Tool::Pen,
        Kind::Segment { arrow: false, .. } => Tool::Line,
        Kind::Segment { arrow: true, .. } => Tool::Arrow,
        Kind::Triangle(_) => Tool::Triangle,
        Kind::Rectangle { .. } => Tool::Rectangle,
        Kind::Ellipse { .. } => Tool::Ellipse,
        Kind::Text(_) => Tool::Text,
    }
}

/// A rectangle that holds `kind` drawn at `size`, with room for an arrow's head.
fn reach_of(kind: &Kind, size: f64) -> Rect {
    let reach = size * 6.0 + 32.0;
    kind.extent().inflate(reach, reach)
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x0 <= b.x1 && b.x0 <= a.x1 && a.y0 <= b.y1 && b.y0 <= a.y1
}

/// The damage a stroke's last points make: the end of the line and its cap.
fn tail_bounds(live: &Live) -> Rect {
    let tip = live.tip();
    whole_bounds(live.points().iter().rev().take(6).chain(&tip), live.size())
}

/// Where a stroke in progress is drawn, its tip too.
fn drawn_bounds(live: &Live, size: f64) -> Rect {
    let tip = live.tip();
    whole_bounds(live.points().iter().chain(&tip), size)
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
        mods: Modifiers,
    }

    impl Mouse {
        fn new() -> Self {
            Self {
                model: Model::new(Options::default()),
                now: Instant::now(),
                mods: Modifiers::default(),
            }
        }

        fn event(&mut self, action: Action, button: Button, x: f64, y: f64) {
            self.now += Duration::from_millis(5);
            self.model
                .pointer(action, button, Point::new(x, y), self.mods, self.now);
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
        assert_eq!(mouse.model.snapshot().annotated, ["desktop"]);
        mouse.model.undo();
        assert_eq!(count(&mouse), 0);
        assert_eq!(mouse.model.snapshot().annotated, [] as [&str; 0]);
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
            .document_ref("desktop")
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
    fn canvases_have_their_own_documents_and_histories() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (0.0, 20.0), (100.0, 20.0));
        mouse.model.set_canvas("board");
        assert_eq!(count(&mouse), 0);
        mouse.drag(Tool::Line, (0.0, 40.0), (100.0, 40.0));
        mouse.model.undo();
        assert_eq!(count(&mouse), 0);
        assert_eq!(
            mouse.model.snapshot().annotated,
            ["desktop"],
            "the desktop document is untouched"
        );
        mouse.model.set_canvas("desktop");
        assert_eq!(count(&mouse), 1);
        mouse.model.clear("desktop");
        assert_eq!(mouse.model.snapshot().annotated, [] as [&str; 0]);
        mouse.model.undo();
        assert_eq!(
            mouse.model.snapshot().annotated,
            ["desktop"],
            "a clear is one step"
        );
    }

    #[test]
    fn a_clear_of_another_canvas_damages_it_and_an_unknown_name_stays_unknown() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (0.0, 20.0), (100.0, 20.0));
        mouse.model.set_canvas("board");
        mouse.model.take_damage();
        mouse.model.clear("desktop");
        assert!(mouse.model.has_damage("desktop"));
        assert!(!mouse.model.has_damage("board"));
        mouse.model.clear("never");
        mouse.model.discard("never");
        assert!(!mouse.model.has_damage("never"));
        assert!(mouse.model.scene("never").is_empty());
        mouse.model.set_canvas("never");
        mouse.model.set_canvas("board");
        assert_eq!(mouse.model.snapshot().annotated, [] as [&str; 0]);
    }

    #[test]
    fn a_discard_drops_the_document_and_its_history() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (0.0, 20.0), (100.0, 20.0));
        mouse.model.set_canvas("board");
        mouse.drag(Tool::Line, (0.0, 40.0), (100.0, 40.0));
        mouse.model.discard("desktop");
        assert!(mouse.model.has_damage("desktop"));
        assert_eq!(mouse.model.snapshot().annotated, ["board"]);
        mouse.model.set_canvas("desktop");
        assert_eq!(count(&mouse), 0);
        mouse.model.undo();
        assert_eq!(count(&mouse), 0, "no history is left");
        mouse.model.set_canvas("board");
        mouse.model.discard("board");
        assert_eq!(count(&mouse), 0);
        assert_eq!(
            mouse.model.canvas(),
            "board",
            "the edited canvas stays edited"
        );
        assert_eq!(mouse.model.snapshot().annotated, [] as [&str; 0]);
        mouse.model.undo();
        assert_eq!(count(&mouse), 0, "a discarded canvas is fresh");
    }

    #[test]
    fn a_discard_of_the_edited_canvas_drops_the_typed_text() {
        let mut mouse = Mouse::new();
        mouse.model.set_tool(Tool::Text);
        mouse.event(Action::Down, Button::Left, 40.0, 40.0);
        mouse.event(Action::Up, Button::Left, 40.0, 40.0);
        mouse.model.key("H", Modifiers::default());
        assert!(mouse.model.snapshot().editing_text);
        mouse.model.discard("desktop");
        assert!(!mouse.model.snapshot().editing_text);
        assert_eq!(count(&mouse), 0, "the text isn't committed");
    }

    #[test]
    fn a_stroke_in_progress_is_dropped_by_a_canvas_switch_and_lands_on_neither() {
        let mut mouse = Mouse::new();
        mouse.event(Action::Down, Button::Left, 10.0, 10.0);
        mouse.event(Action::Move, Button::Other, 80.0, 10.0);
        mouse.model.set_canvas("board");
        mouse.event(Action::Up, Button::Left, 90.0, 10.0);
        assert_eq!(count(&mouse), 0);
        mouse.model.set_canvas("desktop");
        assert_eq!(count(&mouse), 0);
        assert_eq!(mouse.model.snapshot().annotated, [] as [&str; 0]);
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
                .values()
                .flatten()
                .all(Rect::is_finite)
        );
    }

    // ----- selection

    fn kinds(mouse: &Mouse) -> Vec<Kind> {
        mouse
            .model
            .document_ref("desktop")
            .elements()
            .iter()
            .map(|element| element.kind.clone())
            .collect()
    }

    fn selected_count(mouse: &Mouse) -> usize {
        mouse.model.selection.len()
    }

    /// A press and release at one point with the select tool.
    fn click(mouse: &mut Mouse, x: f64, y: f64) {
        mouse.model.set_tool(Tool::Select);
        mouse.event(Action::Down, Button::Left, x, y);
        mouse.event(Action::Up, Button::Left, x, y);
    }

    fn drag_with_select(mouse: &mut Mouse, from: (f64, f64), to: (f64, f64)) {
        mouse.model.set_tool(Tool::Select);
        mouse.event(Action::Down, Button::Left, from.0, from.1);
        mouse.event(
            Action::Move,
            Button::Other,
            f64::midpoint(from.0, to.0),
            f64::midpoint(from.1, to.1),
        );
        mouse.event(Action::Move, Button::Other, to.0, to.1);
        mouse.event(Action::Up, Button::Left, to.0, to.1);
    }

    fn rectangle(mouse: &mut Mouse) {
        mouse.drag(Tool::Rectangle, (10.0, 10.0), (210.0, 110.0));
    }

    fn close(a: Point, b: Point) -> bool {
        (a - b).hypot() < 1e-6
    }

    /// The arc a pen drag follows, in steps of 3.75 px.
    const ARC_STEP: f64 = 3.75;

    fn on_arc(step: u32) -> Point {
        let angle = f64::from(step) * ARC_STEP / 150.0;
        Point::new(200.0 + 150.0 * angle.cos(), 200.0 + 150.0 * angle.sin())
    }

    /// A pen drag of 60 moves along the arc, with a raster job's flush after every `every` moves
    /// and at the end; the pointer's last place.
    fn pen_drag(model: &mut Model, every: u32) -> Point {
        let now = Instant::now();
        model.set_tool(Tool::Pen);
        let mods = Modifiers::default();
        model.pointer(Action::Down, Button::Left, on_arc(0), mods, now);
        model.flush();
        for step in 1..=60 {
            model.pointer(Action::Move, Button::Other, on_arc(step), mods, now);
            if step % every == 0 {
                model.flush();
            }
        }
        model.flush();
        on_arc(60)
    }

    fn preview_extent(model: &Model) -> Rect {
        model
            .preview()
            .map(|preview| preview.kind.extent())
            .expect("a shape")
    }

    fn damaged(model: &mut Model, extent: Rect) -> bool {
        let damage = model.take_damage().remove("desktop").unwrap_or_default();
        [
            Point::new(extent.x0, extent.y0),
            Point::new(extent.x1, extent.y0),
            Point::new(extent.x0, extent.y1),
            Point::new(extent.x1, extent.y1),
        ]
        .into_iter()
        .all(|corner| damage.iter().any(|rect| rect.contains(corner)))
    }

    #[test]
    fn a_shape_drag_damages_the_shape_it_draws_and_the_one_it_drew() {
        let now = Instant::now();
        let mods = Modifiers::default();
        let mut model = Model::new(Options::default());
        model.set_tool(Tool::Triangle);
        model.pointer(
            Action::Down,
            Button::Left,
            Point::new(100.0, 400.0),
            mods,
            now,
        );
        model.pointer(
            Action::Move,
            Button::Other,
            Point::new(900.0, 400.0),
            mods,
            now,
        );
        let before = preview_extent(&model);
        model.take_damage();
        // the corners stand off the drag's axis by more than any fixed margin
        model.pointer(
            Action::Move,
            Button::Other,
            Point::new(100.0, 1200.0),
            mods,
            now,
        );
        let after = preview_extent(&model);
        assert!(damaged(&mut model, before.union(after)));
    }

    #[test]
    fn a_release_away_from_the_last_move_damages_the_last_drawn_shape() {
        let now = Instant::now();
        let mods = Modifiers::default();
        let mut model = Model::new(Options::default());
        model.set_tool(Tool::Rectangle);
        model.pointer(
            Action::Down,
            Button::Left,
            Point::new(100.0, 100.0),
            mods,
            now,
        );
        model.pointer(
            Action::Move,
            Button::Other,
            Point::new(900.0, 900.0),
            mods,
            now,
        );
        let drawn = preview_extent(&model);
        model.take_damage();
        model.pointer(
            Action::Up,
            Button::Left,
            Point::new(300.0, 300.0),
            mods,
            now,
        );
        assert!(damaged(&mut model, drawn));
    }

    #[test]
    fn a_modifier_that_changes_a_shape_damages_the_old_one_too() {
        let now = Instant::now();
        let mods = Modifiers::default();
        let mut model = Model::new(Options::default());
        model.set_tool(Tool::Ellipse);
        model.pointer(
            Action::Down,
            Button::Left,
            Point::new(500.0, 500.0),
            mods,
            now,
        );
        model.pointer(
            Action::Move,
            Button::Other,
            Point::new(900.0, 700.0),
            mods,
            now,
        );
        let before = preview_extent(&model);
        model.take_damage();
        // Alt centres the ellipse on the press
        model.set_modifiers(Modifiers {
            alt: true,
            ..Modifiers::default()
        });
        let after = preview_extent(&model);
        assert!(damaged(&mut model, before.union(after)));
    }

    fn live_points(model: &Model) -> Vec<Point> {
        match model.preview().map(|preview| preview.kind) {
            Some(Kind::Freehand(points)) => points,
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_pen_drag_draws_the_same_stroke_however_often_jobs_run() {
        let mut every_move = Model::new(Options::default());
        pen_drag(&mut every_move, 1);
        let mut every_sixteenth = Model::new(Options::default());
        pen_drag(&mut every_sixteenth, 16);
        assert_eq!(live_points(&every_move), live_points(&every_sixteenth));
    }

    #[test]
    fn a_pen_line_reaches_the_pointer_while_drawn_and_after_the_release() {
        let mut model = Model::new(Options::default());
        let pointer = pen_drag(&mut model, 16);
        let end = *live_points(&model).last().expect("a stroke");
        // the alignment moves the line by under a pixel
        assert!((pointer - end).hypot() < 1.0, "{end:?} for {pointer:?}");
        model.pointer(
            Action::Up,
            Button::Left,
            pointer,
            Modifiers::default(),
            Instant::now(),
        );
        let committed = model.document_ref("desktop").elements();
        let Some(Kind::Freehand(points)) = committed.first().map(|element| &element.kind) else {
            panic!("no stroke");
        };
        let end = *points.last().expect("a point");
        assert!((pointer - end).hypot() < 1.0, "{end:?} for {pointer:?}");
    }

    fn only_rectangle(mouse: &Mouse) -> (Point, Point) {
        match kinds(mouse).first() {
            Some(Kind::Rectangle { min, max }) => (*min, *max),
            other => panic!("not a rectangle: {other:?}"),
        }
    }

    #[test]
    fn the_topmost_element_a_click_hits_is_selected_and_a_hollow_shape_is_hit_on_its_outline() {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        mouse.drag(Tool::Line, (90.0, 60.0), (130.0, 60.0));
        click(&mut mouse, 110.0, 63.0);
        assert_eq!(selected_count(&mouse), 1);
        let line = mouse.model.selection.first().copied();
        click(&mut mouse, 110.0, 40.0);
        assert_eq!(selected_count(&mouse), 0, "the hollow inside is no hit");
        click(&mut mouse, 10.0, 40.0);
        assert_ne!(
            mouse.model.selection.first().copied(),
            line,
            "the rectangle"
        );
        click(&mut mouse, 110.0, 70.0);
        assert_eq!(
            selected_count(&mouse),
            0,
            "beyond the slop of the line: nothing"
        );
        click(&mut mouse, 110.0, 62.0);
        assert_eq!(mouse.model.selection.first().copied(), line);
    }

    #[test]
    fn a_filled_shape_and_every_kind_are_hit_inside_or_on_their_stroke() {
        for (tool, inside) in [
            (Tool::Pen, (60.0, 60.0)),
            (Tool::Arrow, (60.0, 60.0)),
            (Tool::Line, (60.0, 60.0)),
        ] {
            let mut mouse = Mouse::new();
            mouse.drag(tool, (10.0, 60.0), (110.0, 60.0));
            click(&mut mouse, inside.0, inside.1);
            assert_eq!(selected_count(&mouse), 1, "{tool:?}");
        }
        for tool in [Tool::Triangle, Tool::Rectangle, Tool::Ellipse] {
            let mut mouse = Mouse::new();
            mouse.model.set_tool(tool);
            mouse.model.set_filled(true);
            mouse.drag(tool, (10.0, 10.0), (110.0, 90.0));
            click(&mut mouse, 60.0, 50.0);
            assert_eq!(selected_count(&mouse), 1, "{tool:?} filled");
        }
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Ellipse, (10.0, 10.0), (110.0, 90.0));
        click(&mut mouse, 60.0, 50.0);
        assert_eq!(
            selected_count(&mouse),
            0,
            "a hollow ellipse is no hit inside"
        );
        click(&mut mouse, 110.0, 50.0);
        assert_eq!(selected_count(&mouse), 1, "on its curve");
    }

    #[test]
    fn control_toggles_and_a_click_on_nothing_clears_and_there_is_no_marquee() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (10.0, 20.0), (100.0, 20.0));
        mouse.drag(Tool::Line, (10.0, 80.0), (100.0, 80.0));
        click(&mut mouse, 50.0, 20.0);
        mouse.mods.control = true;
        click(&mut mouse, 50.0, 80.0);
        assert_eq!(selected_count(&mouse), 2);
        click(&mut mouse, 50.0, 20.0);
        assert_eq!(selected_count(&mouse), 1, "toggled off");
        click(&mut mouse, 300.0, 300.0);
        assert_eq!(
            selected_count(&mouse),
            1,
            "a control click on nothing changes nothing"
        );
        mouse.mods.control = false;
        drag_with_select(&mut mouse, (300.0, 0.0), (0.0, 300.0));
        assert_eq!(
            selected_count(&mouse),
            0,
            "a drag from nothing clears: no marquee"
        );
    }

    #[test]
    fn a_drag_moves_the_whole_selection_as_one_step_and_undo_puts_it_back() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (10.0, 20.0), (100.0, 20.0));
        mouse.drag(Tool::Line, (10.0, 80.0), (100.0, 80.0));
        let before = kinds(&mouse);
        click(&mut mouse, 50.0, 20.0);
        mouse.mods.control = true;
        click(&mut mouse, 50.0, 80.0);
        mouse.mods.control = false;
        drag_with_select(&mut mouse, (50.0, 20.0), (80.0, 45.0));
        assert_ne!(kinds(&mouse), before);
        let Some(Kind::Segment { from, .. }) = kinds(&mouse).first().cloned() else {
            panic!("a line")
        };
        assert!(
            (from.x - 40.0).abs() < 1e-9 && (from.y - 45.0).abs() < 1e-9,
            "{from:?}"
        );
        mouse.model.undo();
        assert_eq!(kinds(&mouse), before, "one step for both");
        mouse.model.redo();
        assert_ne!(kinds(&mouse), before);
    }

    #[test]
    fn a_click_without_a_drag_moves_nothing_and_records_nothing() {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        let steps = mouse.model.document_ref("desktop").undoable();
        click(&mut mouse, 10.0, 40.0);
        assert_eq!(mouse.model.document_ref("desktop").undoable(), steps);
    }

    #[test]
    fn a_live_move_shows_in_the_document_and_the_outline_follows_it() {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        click(&mut mouse, 10.0, 40.0);
        let at = mouse.model.snapshot().selection.rect;
        mouse.event(Action::Down, Button::Left, 10.0, 40.0);
        mouse.event(Action::Move, Button::Other, 40.0, 70.0);
        let moving = mouse.model.snapshot();
        assert_eq!(moving.cursor, Cursor::Move);
        assert!((moving.selection.rect.x0 - (at.x0 + 30.0)).abs() < 1e-9);
        assert_eq!(moving.selection.handles.len(), 0);
        let live = mouse.model.document_ref("desktop").elements()[0].bounds;
        assert!(
            (live.x0 - 30.0 - at.x0 - 4.0).abs() < 1.5,
            "the document shows the move"
        );
        assert!(mouse.model.has_damage("desktop"));
        mouse.model.cancel();
        assert_eq!(
            only_rectangle(&mouse).0,
            Point::new(10.0, 10.0),
            "cancel restores"
        );
    }

    fn corner_of(mouse: &mut Mouse, x: bool, y: bool) -> Point {
        let rect = mouse.model.snapshot().selection.rect;
        Point::new(
            if x { rect.x1 } else { rect.x0 },
            if y { rect.y1 } else { rect.y0 },
        )
    }

    #[test]
    fn a_corner_handle_resizes_a_rectangle_and_flips_past_the_opposite_corner() {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        click(&mut mouse, 10.0, 40.0);
        let corner = corner_of(&mut mouse, true, true);
        assert_eq!(
            mouse.model.snapshot().selection.handles.len(),
            0,
            "the outline is the handle"
        );
        mouse.model.hover = Some(corner);
        assert_eq!(mouse.model.snapshot().cursor, Cursor::NwseResize);
        drag_with_select(
            &mut mouse,
            (corner.x, corner.y),
            (corner.x + 40.0, corner.y + 20.0),
        );
        let (min, max) = only_rectangle(&mouse);
        assert!(close(min, Point::new(10.0, 10.0)) && close(max, Point::new(250.0, 130.0)));
        mouse.model.undo();
        let (min, max) = only_rectangle(&mouse);
        assert!(close(min, Point::new(10.0, 10.0)) && close(max, Point::new(210.0, 110.0)));
        click(&mut mouse, 10.0, 40.0);
        let corner = corner_of(&mut mouse, true, true);
        drag_with_select(&mut mouse, (corner.x, corner.y), (-50.0, -30.0));
        let (min, max) = only_rectangle(&mouse);
        assert!(
            min.x < max.x && min.y < max.y,
            "flipped, still ordered: {min:?} {max:?}"
        );
        assert!(
            close(max, Point::new(10.0, 10.0)),
            "the fixed corner stays: {max:?}"
        );
    }

    #[test]
    fn shift_makes_a_resized_rectangle_square_alt_grows_from_the_centre_and_an_edge_moves_one_side()
    {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        click(&mut mouse, 10.0, 40.0);
        let corner = corner_of(&mut mouse, true, true);
        mouse.mods.shift = true;
        drag_with_select(
            &mut mouse,
            (corner.x, corner.y),
            (corner.x + 10.0, corner.y + 60.0),
        );
        let (min, max) = only_rectangle(&mouse);
        assert!(
            ((max.x - min.x) - (max.y - min.y)).abs() < 1e-9,
            "{min:?} {max:?}"
        );
        mouse.model.undo();
        mouse.mods.shift = false;
        click(&mut mouse, 10.0, 40.0);
        mouse.mods.alt = true;
        drag_with_select(
            &mut mouse,
            (corner.x, corner.y),
            (corner.x + 20.0, corner.y + 10.0),
        );
        let (min, max) = only_rectangle(&mouse);
        assert!(
            close(min.midpoint(max), Point::new(110.0, 60.0)),
            "the centre stays"
        );
        assert!(((max.x - min.x) - 240.0).abs() < 1e-6 && ((max.y - min.y) - 120.0).abs() < 1e-6);
        mouse.model.undo();
        mouse.mods.alt = false;
        click(&mut mouse, 10.0, 40.0);
        let rect = mouse.model.snapshot().selection.rect;
        let right = Point::new(rect.x1, f64::midpoint(rect.y0, rect.y1));
        mouse.model.hover = Some(right);
        assert_eq!(mouse.model.snapshot().cursor, Cursor::EwResize);
        drag_with_select(
            &mut mouse,
            (right.x, right.y),
            (right.x + 30.0, right.y + 50.0),
        );
        let (min, max) = only_rectangle(&mouse);
        assert!(close(min, Point::new(10.0, 10.0)) && close(max, Point::new(240.0, 110.0)));
    }

    #[test]
    fn modifiers_pressed_mid_drag_apply_to_the_original() {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        click(&mut mouse, 10.0, 40.0);
        let corner = corner_of(&mut mouse, true, true);
        mouse.event(Action::Down, Button::Left, corner.x, corner.y);
        mouse.event(
            Action::Move,
            Button::Other,
            corner.x + 10.0,
            corner.y + 60.0,
        );
        mouse.model.set_modifiers(Modifiers {
            shift: true,
            ..Modifiers::default()
        });
        mouse.model.flush();
        let (min, max) = only_rectangle(&mouse);
        assert!(
            ((max.x - min.x) - (max.y - min.y)).abs() < 1e-9,
            "square at once"
        );
        mouse.model.set_modifiers(Modifiers::default());
        mouse.model.flush();
        let (min, max) = only_rectangle(&mouse);
        assert!(
            close(max, Point::new(220.0, 170.0)),
            "free again: {min:?} {max:?}"
        );
    }

    #[test]
    fn a_line_endpoint_snaps_to_45_degrees_with_shift_and_a_triangle_vertex_follows_the_pointer() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (10.0, 100.0), (110.0, 100.0));
        click(&mut mouse, 60.0, 100.0);
        assert_eq!(mouse.model.snapshot().selection.handles.len(), 2);
        assert!(!mouse.model.snapshot().selection.outline);
        mouse.mods.shift = true;
        drag_with_select(&mut mouse, (110.0, 100.0), (150.0, 40.0));
        let Some(Kind::Segment { from, to, .. }) = kinds(&mouse).first().cloned() else {
            panic!("a line")
        };
        assert_eq!(from, Point::new(10.0, 100.0));
        assert!(
            ((to.x - from.x).abs() - (to.y - from.y).abs()).abs() < 1e-6,
            "{to:?}"
        );
        mouse.mods.shift = false;

        let mut mouse = Mouse::new();
        mouse.drag(Tool::Triangle, (50.0, 20.0), (50.0, 120.0));
        click(&mut mouse, 50.0, 120.0);
        let handles = mouse.model.snapshot().selection.handles;
        assert_eq!(handles.len(), 3);
        let first = handles[0];
        drag_with_select(
            &mut mouse,
            (first.x, first.y),
            (first.x + 25.0, first.y - 10.0),
        );
        let drawn = mouse.model.snapshot().selection.handles[0];
        assert!(
            ((drawn.x - first.x) - 25.0).abs() < 1e-3 && ((drawn.y - first.y) + 10.0).abs() < 1e-3
        );
    }

    #[test]
    fn a_rounded_triangles_vertex_is_dragged_by_where_it_is_drawn() {
        let mut mouse = Mouse::new();
        mouse.model.props.get_mut(Tool::Triangle).roundness = 1.0;
        mouse.drag(Tool::Triangle, (50.0, 20.0), (50.0, 140.0));
        click(&mut mouse, 50.0, 140.0);
        let before = mouse.model.snapshot().selection.handles[1];
        drag_with_select(
            &mut mouse,
            (before.x, before.y),
            (before.x + 17.0, before.y + 9.0),
        );
        let after = mouse.model.snapshot().selection.handles[1];
        assert!(
            ((after.x - before.x) - 17.0).abs() < 1e-3,
            "{before:?} {after:?}"
        );
        assert!(((after.y - before.y) - 9.0).abs() < 1e-3);
    }

    #[test]
    fn freehand_has_no_handles_and_only_moves() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Pen, (10.0, 10.0), (110.0, 10.0));
        click(&mut mouse, 60.0, 10.0);
        let selection = mouse.model.snapshot().selection;
        assert!(selection.outline && selection.handles.is_empty());
        let corner = Point::new(selection.rect.x1, selection.rect.y1);
        mouse.event(Action::Down, Button::Left, corner.x, corner.y);
        assert!(!matches!(
            mouse.model.interaction,
            Interaction::Resizing { .. }
        ));
    }

    #[test]
    fn the_selection_view_hides_while_a_handle_is_dragged() {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        click(&mut mouse, 10.0, 40.0);
        let corner = corner_of(&mut mouse, true, true);
        assert!(mouse.model.snapshot().selection.visible);
        mouse.event(Action::Down, Button::Left, corner.x, corner.y);
        assert!(!mouse.model.snapshot().selection.visible);
        mouse.event(Action::Up, Button::Left, corner.x, corner.y);
        assert!(mouse.model.snapshot().selection.visible);
    }

    #[test]
    fn a_restyle_applies_to_every_selected_element_as_one_step() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (10.0, 20.0), (100.0, 20.0));
        mouse.drag(Tool::Rectangle, (10.0, 60.0), (100.0, 120.0));
        mouse.model.select_all();
        assert_eq!(mouse.model.snapshot().tool, Tool::Select);
        assert_eq!(selected_count(&mouse), 2);
        let steps = mouse.model.document_ref("desktop").undoable();
        mouse.model.set_color([1, 2, 3], 0.5);
        let styles = |mouse: &Mouse| -> Vec<Style> {
            mouse
                .model
                .document_ref("desktop")
                .elements()
                .iter()
                .map(|e| e.style)
                .collect()
        };
        assert!(
            styles(&mouse)
                .iter()
                .all(|s| s.rgb == [1, 2, 3] && (s.opacity - 0.5).abs() < 1e-9)
        );
        assert_eq!(mouse.model.document_ref("desktop").undoable(), steps + 1);
        let adjusted = mouse.model.step(Property::Size, 2).map(|(a, _)| a);
        assert!(adjusted.is_some());
        assert!(
            styles(&mouse).iter().all(|s| (s.size - 7.0).abs() < 1e-9),
            "{:?}",
            styles(&mouse)
        );
        assert_eq!(mouse.model.document_ref("desktop").undoable(), steps + 2);
        let fill = mouse.model.set_filled(true).expect("a rectangle fills");
        assert_eq!(fill.property, Property::Fill);
        assert_eq!(
            styles(&mouse).iter().filter(|s| s.filled).count(),
            1,
            "the line has no fill"
        );
        mouse.model.undo();
        mouse.model.undo();
        mouse.model.undo();
        assert!(
            styles(&mouse)
                .iter()
                .all(|s| (s.size - 5.0).abs() < 1e-9 && s.rgb != [1, 2, 3])
        );
    }

    #[test]
    fn select_all_needs_elements_and_delete_removes_the_selection_as_one_step() {
        let mut mouse = Mouse::new();
        mouse.model.select_all();
        assert_eq!(
            mouse.model.snapshot().tool,
            Tool::Pen,
            "an empty document: no change"
        );
        for y in [20.0, 60.0, 100.0] {
            mouse.drag(Tool::Line, (10.0, y), (100.0, y));
        }
        click(&mut mouse, 50.0, 20.0);
        mouse.model.delete_selection();
        assert_eq!(count(&mouse), 2);
        assert_eq!(selected_count(&mouse), 0);
        mouse.model.undo();
        assert_eq!(count(&mouse), 3);
        mouse.model.select_all();
        mouse.model.delete_selection();
        assert_eq!(count(&mouse), 0);
        mouse.model.undo();
        assert_eq!(count(&mouse), 3, "all at once is one step");
    }

    #[test]
    fn escape_ends_the_interaction_then_clears_the_selection_then_has_nothing_to_cancel() {
        let mut mouse = Mouse::new();
        rectangle(&mut mouse);
        click(&mut mouse, 10.0, 40.0);
        mouse.event(Action::Down, Button::Left, 10.0, 40.0);
        mouse.event(Action::Move, Button::Other, 60.0, 80.0);
        assert_eq!(mouse.model.cancel(), Cancelled::Interaction);
        assert_eq!(selected_count(&mouse), 1, "the selection stays");
        assert_eq!(only_rectangle(&mouse).0, Point::new(10.0, 10.0));
        assert_eq!(mouse.model.cancel(), Cancelled::Selection);
        assert_eq!(selected_count(&mouse), 0);
        assert_eq!(mouse.model.cancel(), Cancelled::Nothing);
    }

    #[test]
    fn the_selection_clears_on_undo_redo_a_tool_switch_a_clear_and_the_end_of_the_session() {
        let select = |mouse: &mut Mouse| {
            rectangle(mouse);
            click(mouse, 10.0, 40.0);
            assert_eq!(selected_count(mouse), 1);
        };
        let mut mouse = Mouse::new();
        select(&mut mouse);
        mouse.model.undo();
        assert_eq!(selected_count(&mouse), 0);
        mouse.model.redo();
        click(&mut mouse, 10.0, 40.0);
        mouse.model.redo();
        assert_eq!(selected_count(&mouse), 0, "redo clears it too");
        click(&mut mouse, 10.0, 40.0);
        mouse.model.set_tool(Tool::Line);
        assert_eq!(selected_count(&mouse), 0);
        click(&mut mouse, 10.0, 40.0);
        mouse.model.clear("desktop");
        assert_eq!(selected_count(&mouse), 0);
        mouse.model.undo();
        click(&mut mouse, 10.0, 40.0);
        mouse.model.set_active(true);
        mouse.model.set_active(false);
        assert_eq!(selected_count(&mouse), 0);
    }

    #[test]
    fn the_cursor_is_move_over_the_single_selected_body_and_a_crosshair_elsewhere() {
        let mut mouse = Mouse::new();
        mouse.model.set_tool(Tool::Rectangle);
        mouse.model.set_filled(true);
        mouse.drag(Tool::Rectangle, (10.0, 10.0), (210.0, 110.0));
        click(&mut mouse, 100.0, 60.0);
        mouse.event(Action::Move, Button::Other, 100.0, 60.0);
        assert_eq!(mouse.model.snapshot().cursor, Cursor::Move);
        mouse.event(Action::Move, Button::Other, 400.0, 400.0);
        assert_eq!(mouse.model.snapshot().cursor, Cursor::Crosshair);
    }

    #[test]
    fn the_erased_selected_element_leaves_the_selection() {
        let mut mouse = Mouse::new();
        mouse.drag(Tool::Line, (10.0, 20.0), (100.0, 20.0));
        click(&mut mouse, 50.0, 20.0);
        mouse.event(Action::Down, Button::Middle, 50.0, 20.0);
        mouse.event(Action::Move, Button::Other, 60.0, 60.0);
        mouse.event(Action::Up, Button::Middle, 60.0, 60.0);
        assert_eq!(count(&mouse), 0);
        assert_eq!(selected_count(&mouse), 0);
    }

    proptest::proptest! {
        #[test]
        fn a_move_then_undo_is_the_identity(
            dx in -500.0_f64..500.0,
            dy in -500.0_f64..500.0,
            from in proptest::sample::select(vec![(10.0, 40.0), (110.0, 10.0), (60.0, 90.0)]),
        ) {
            let mut mouse = Mouse::new();
            rectangle(&mut mouse);
            mouse.drag(Tool::Line, (10.0, 150.0), (200.0, 180.0));
            let before = kinds(&mouse);
            click(&mut mouse, 10.0, 40.0);
            let steps = mouse.model.document_ref("desktop").undoable();
            drag_with_select(&mut mouse, from, (from.0 + dx, from.1 + dy));
            if mouse.model.document_ref("desktop").undoable() > steps {
                mouse.model.undo();
            }
            proptest::prop_assert_eq!(kinds(&mouse), before);
        }

        #[test]
        fn resizing_a_square_with_shift_keeps_it_square(
            corner in 0_usize..8,
            dx in -400.0_f64..400.0,
            dy in -400.0_f64..400.0,
        ) {
            let mut mouse = Mouse::new();
            mouse.drag(Tool::Rectangle, (10.0, 10.0), (110.0, 110.0));
            click(&mut mouse, 10.0, 60.0);
            let rect = mouse.model.snapshot().selection.rect;
            let (x, y) = [
                (rect.x0, rect.y0), (rect.x1, rect.y0), (rect.x0, rect.y1), (rect.x1, rect.y1),
                (rect.x0, f64::midpoint(rect.y0, rect.y1)), (rect.x1, f64::midpoint(rect.y0, rect.y1)),
                (f64::midpoint(rect.x0, rect.x1), rect.y0), (f64::midpoint(rect.x0, rect.x1), rect.y1),
            ][corner];
            mouse.mods.shift = true;
            drag_with_select(&mut mouse, (x, y), (x + dx, y + dy));
            let (min, max) = only_rectangle(&mouse);
            proptest::prop_assert!(((max.x - min.x) - (max.y - min.y)).abs() < 1e-6, "{min:?} {max:?}");
        }
    }
}
