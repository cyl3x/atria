//! What the `Sketch` global declares.

use atria_core::ImageAnswer;
use atria_core::definition::{
    Action, Color, Event, FunctionOver, KeyboardModifiers, Length, MouseCursor, PointerEventButton,
    PointerEventKind, PointerScrollSource, Project, Query, Shape, View,
};
use kurbo::Rect;

use crate::model::{BrushKind, Cursor, DEFAULT_CANVAS, Property, Selected, Snapshot};
use crate::tool::Tool;

fn color_of([red, green, blue]: [u8; 3], opacity: f64) -> Color {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "rounded and clamped to 0..=255"
    )]
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color {
        red,
        green,
        blue,
        alpha,
    }
}

/// Whether each shape tool fills its shapes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub struct SketchFills {
    /// Whether triangles are filled.
    pub triangle: bool,
    /// Whether rectangles are filled.
    pub rectangle: bool,
    /// Whether ellipses are filled.
    pub ellipse: bool,
}

/// What the config draws at the pointer while the tool hides the system cursor.
#[derive(Debug, Clone, Copy, PartialEq, Shape)]
pub struct SketchBrush {
    /// What to draw; `none` when the system cursor shows.
    pub kind: BrushKind,
    /// The diameter or side.
    pub size: Length,
    /// How round a pen's nib is, 0 to 1.
    pub roundness: f64,
    /// The drawing colour, with the opacity as its alpha.
    pub color: Color,
}

/// A point in the layout's coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Shape)]
pub struct SketchPoint {
    /// Horizontally.
    pub x: Length,
    /// Vertically.
    pub y: Length,
}

/// A rectangle in the layout's coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Shape)]
pub struct SketchRect {
    /// Left edge.
    pub x: Length,
    /// Top edge.
    pub y: Length,
    /// Width.
    pub width: Length,
    /// Height.
    pub height: Length,
}

impl From<Rect> for SketchRect {
    fn from(rect: Rect) -> Self {
        Self {
            x: Length(rect.x0),
            y: Length(rect.y0),
            width: Length(rect.width()),
            height: Length(rect.height()),
        }
    }
}

/// What to draw of the selection, in the layout's coordinates.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct SketchSelection {
    /// Whether to draw it: something is selected and no handle is being dragged.
    pub visible: bool,
    /// Left edge of the rectangle around the selected elements, 4 pixels off their bounds.
    pub x: Length,
    /// Top edge.
    pub y: Length,
    /// Width.
    pub width: Length,
    /// Height.
    pub height: Length,
    /// Whether the rectangle is drawn: a line, an arrow and a triangle have dots instead.
    pub outlined: bool,
    /// The dots of the handles to drag, for the one selected element that has them.
    pub handles: Vec<SketchPoint>,
}

impl Default for SketchSelection {
    fn default() -> Self {
        Self::from(&Selected::default())
    }
}

impl From<&Selected> for SketchSelection {
    fn from(selected: &Selected) -> Self {
        Self {
            visible: selected.visible,
            x: Length(selected.rect.x0),
            y: Length(selected.rect.y0),
            width: Length(selected.rect.width()),
            height: Length(selected.rect.height()),
            outlined: selected.outline,
            handles: selected
                .handles
                .iter()
                .map(|point| SketchPoint {
                    x: Length(point.x),
                    y: Length(point.y),
                })
                .collect(),
        }
    }
}

/// One tile of the drawing, in the asking output's logical pixels.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct SketchTile {
    /// Left edge, relative to the output.
    pub x: Length,
    /// Top edge, relative to the output.
    pub y: Length,
    /// Width in logical pixels.
    pub width: Length,
    /// Height in logical pixels.
    pub height: Length,
    /// The pixels, at the asking window's scale.
    pub image: ImageAnswer,
}

/// Annotations drawn over the desktop, on a board or anywhere else the config names.
///
/// A canvas is a name the config picks; each has one document for every window and output, which
/// the first `set-canvas` or stroke on it creates. Points and rectangles are in the layout's
/// coordinates; only the tiles are relative to an output. Nothing runs and nothing is held for a
/// canvas no window asks tiles of, and the documents stay.
#[derive(Debug, Clone, PartialEq, View)]
#[view(global = "Sketch")]
pub struct SketchView {
    /// The tool the pointer draws with.
    pub tool: Tool,
    /// The colour of the current target: the tool's colour, with its opacity as the alpha.
    pub color: Color,
    /// The tool's size.
    pub size: Length,
    /// The tool's opacity, 0.05 to 1.
    pub opacity: f64,
    /// The tool's roundness, 0 to 1.
    pub roundness: f64,
    /// Whether the tool fills its shapes.
    pub filled: bool,
    /// Whether each shape tool fills its shapes.
    pub fills: SketchFills,
    /// The canvas that is edited, `desktop` until `set-canvas` names another.
    pub canvas: String,
    /// The pointer's cursor over the drawing.
    pub cursor: MouseCursor,
    /// What to draw at the pointer in place of the system cursor.
    pub brush: SketchBrush,
    /// The modifiers last given to `set-modifiers`, pointer or scroll events.
    pub modifiers: KeyboardModifiers,
    /// Whether the drawing session is active.
    pub active: bool,
    /// The selection: drawn by the config.
    pub selection: SketchSelection,
    /// Whether a text is being typed; the keys go to `key-event`.
    pub editing_text: bool,
    /// The caret of the text being typed, 2 pixels wide and centred in its line; empty while a
    /// range is selected.
    pub caret: SketchRect,
    /// The selected range of the text being typed: a rectangle per line.
    #[view(by_position)]
    pub text_highlight: Vec<SketchRect>,
}

impl Default for SketchBrush {
    fn default() -> Self {
        Self {
            kind: BrushKind::default(),
            size: Length(0.0),
            roundness: 0.0,
            color: Color::default(),
        }
    }
}

impl Default for SketchView {
    fn default() -> Self {
        Self {
            tool: Tool::default(),
            color: Color::default(),
            size: Length(0.0),
            opacity: 0.0,
            roundness: 0.0,
            filled: false,
            fills: SketchFills::default(),
            canvas: DEFAULT_CANVAS.to_owned(),
            cursor: MouseCursor::default(),
            brush: SketchBrush::default(),
            modifiers: KeyboardModifiers::default(),
            active: false,
            selection: SketchSelection::default(),
            editing_text: false,
            caret: SketchRect::from(Rect::ZERO),
            text_highlight: Vec::new(),
        }
    }
}

impl Project<Snapshot> for SketchView {
    fn project(state: &Snapshot, (): &()) -> Self {
        let color = color_of(state.rgb, state.opacity);
        Self {
            tool: state.tool,
            color,
            size: Length(state.size),
            opacity: state.opacity,
            roundness: state.roundness,
            filled: state.filled,
            fills: SketchFills {
                triangle: state.fills[0],
                rectangle: state.fills[1],
                ellipse: state.fills[2],
            },
            canvas: state.canvas.clone(),
            cursor: match state.cursor {
                Cursor::Crosshair => MouseCursor::Crosshair,
                Cursor::Hidden => MouseCursor::None,
                Cursor::Text => MouseCursor::Text,
                Cursor::Move => MouseCursor::Move,
                Cursor::NwseResize => MouseCursor::NwseResize,
                Cursor::NeswResize => MouseCursor::NeswResize,
                Cursor::NsResize => MouseCursor::NsResize,
                Cursor::EwResize => MouseCursor::EwResize,
            },
            brush: SketchBrush {
                kind: state.brush,
                size: Length(state.size),
                roundness: state.roundness,
                color,
            },
            modifiers: KeyboardModifiers {
                alt: state.modifiers.alt,
                control: state.modifiers.control,
                shift: state.modifiers.shift,
                meta: false,
            },
            active: state.active,
            selection: SketchSelection::from(&state.selection),
            editing_text: state.editing_text,
            caret: state.caret.into(),
            text_highlight: state
                .highlight
                .iter()
                .copied()
                .map(SketchRect::from)
                .collect(),
        }
    }
}

impl Default for SketchTile {
    fn default() -> Self {
        Self {
            x: Length(0.0),
            y: Length(0.0),
            width: Length(0.0),
            height: Length(0.0),
            image: ImageAnswer::default(),
        }
    }
}

/// The tiles of a canvas that fall on an output.
///
/// A grid anchored at the output's origin, 240 logical pixels a side; only tiles with something
/// in them are listed, left to right in rows from the top. An output off the layout, a size that
/// is not a size and a canvas nothing was drawn on have none; asking creates no canvas. Input
/// goes to the edited canvas only, but the tiles of several canvases can show at once.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<SketchTile>)]
pub struct Tiles {
    /// The canvas.
    pub canvas: String,
    /// The output's left edge in the layout.
    pub x: Length,
    /// The output's top edge in the layout.
    pub y: Length,
    /// The output's width in logical pixels.
    pub width: Length,
    /// The output's height in logical pixels.
    pub height: Length,
    /// The scale of the window that asks, which the runtime fills in.
    #[query(window_scale)]
    pub scale: f32,
}

/// A pointer event at a point of the calling window.
///
/// The point is in the layout's coordinates, which the runtime computes from the window's own.
#[derive(Debug, Action)]
#[action(command, repeat, window_point)]
pub struct PointerEvent {
    /// What happened to the button.
    pub kind: PointerEventKind,
    /// Which button; `other` for a move with none.
    pub button: PointerEventButton,
    /// Horizontally.
    pub x: Length,
    /// Vertically.
    pub y: Length,
    /// The modifiers held at the event.
    pub modifiers: KeyboardModifiers,
}

/// A scroll event: steps the property the modifiers name (none: the size, control: the opacity,
/// shift: the roundness) of the tool. A wheel notch is a step, a finger's slide steps every
/// ten pixels, and a quick wheel steps more. The scroll stops at the default and at each stop
/// until it pauses, reverses, changes its modifiers or ends.
#[derive(Debug, Action)]
#[action(command, repeat)]
pub struct ScrollEvent {
    /// The scroll's distance; negative scrolls up, which increases.
    pub delta: Length,
    /// Where the scroll comes from.
    pub source: PointerScrollSource,
    /// Whether this event ends the scroll, as the fingers lifting from a touchpad does.
    pub stopped: bool,
    /// The modifiers held at the event.
    pub modifiers: KeyboardModifiers,
}

/// A key pressed while a text is typed, which `editing-text` says. The caret moves with the
/// arrow keys, Home and End (Control: by word, to the ends of the text), Shift extends the
/// selection, Backspace and Delete remove a character or the selection (Control with Backspace:
/// a word), Control+A selects all, Shift+Enter inserts a line, Enter ends the text and Escape
/// drops it. Any other key without Control or Alt types its text.
#[derive(Debug, Action)]
#[action(command, repeat)]
pub struct KeyEvent {
    /// The key's text, a `KeyEvent.text`.
    pub text: String,
    /// The modifiers held.
    pub modifiers: KeyboardModifiers,
}

/// Sets the modifiers a shape or a stroke in progress uses, without a pointer event: Shift and
/// Alt pressed during a drag change the shape at once.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetModifiers {
    /// The modifiers held now.
    pub modifiers: KeyboardModifiers,
}

/// Takes back the last step of the edited canvas, dropping a stroke in progress.
#[derive(Debug, Action)]
#[action(command, repeat)]
pub struct Undo;

/// Does again the step that was taken back.
#[derive(Debug, Action)]
#[action(command, repeat)]
pub struct Redo;

/// Drops the stroke, shape or drag in progress; with none, clears the selection; with none,
/// `sketch-nothing-to-cancel` is sent to the window.
#[derive(Debug, Action)]
#[action(command)]
pub struct Cancel;

/// The eraser, or back to the tool before it.
#[derive(Debug, Action)]
#[action(command)]
pub struct ToggleEraser;

/// Fills the shapes of the current tool, or not; a tool that has no fill ignores it.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetFilled {
    /// Whether shapes are filled.
    pub filled: bool,
}

/// Selects every annotation of the edited canvas and switches to the select tool; with none,
/// nothing changes.
#[derive(Debug, Action)]
#[action(command)]
pub struct SelectAll;

/// Removes the selected annotations, as one step that undo takes back.
#[derive(Debug, Action)]
#[action(command)]
pub struct DeleteSelection;

/// Sets the tool. A stroke in progress is dropped, and the selection is cleared.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetTool {
    /// The tool.
    pub tool: Tool,
}

/// Sets the colour of every tool, and the current tool's opacity to the colour's alpha.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetColor {
    /// The colour.
    pub color: Color,
}

/// Edits the canvas `canvas`. A stroke in progress is dropped.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetCanvas {
    /// The canvas.
    pub canvas: String,
}

/// Starts or ends the drawing session: an end drops what is in progress, and a start returns to
/// the default tool unless the options remember the last one.
#[derive(Debug, Action)]
#[action(setter, target = none)]
pub struct SetActive {
    /// Whether the session is active.
    pub active: bool,
}

/// Removes everything on a canvas, as one step that undo takes back.
#[derive(Debug, Action)]
#[action(command)]
pub struct Clear {
    /// The canvas.
    pub canvas: String,
}

/// Drops a canvas with its document and history, which frees what it held. The edited canvas
/// loses its typed text and what is in progress, and is empty after, as a new one.
#[derive(Debug, Action)]
#[action(command)]
pub struct Discard {
    /// The canvas.
    pub canvas: String,
}

/// Whether a canvas has any annotation.
///
/// Answered from the state in the frame that asks, so a bar can show it without waiting for tiles.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = bool)]
pub struct Annotated {
    /// The canvas.
    pub canvas: String,
}

impl FunctionOver<Snapshot> for Annotated {
    fn answer_over(&self, state: &Snapshot, (): &()) -> bool {
        state.annotated.binary_search(&self.canvas).is_ok()
    }
}

/// A property changed by a scroll or a fill, for the feedback label. It reaches the window that
/// acted.
#[derive(Debug, Clone, PartialEq, Event)]
#[event(reply)]
pub struct Adjusted {
    /// What changed.
    pub property: Property,
    /// The new value: pixels for the size, 0 to 1 for the others, 1 or 0 for a fill.
    pub value: f64,
    /// Whether the value is the tool's default.
    pub default: bool,
}

/// An escape with no stroke or shape to drop: the config ends the session. It reaches the
/// window that acted.
#[derive(Debug, Clone, PartialEq, Event)]
#[event(reply)]
pub struct NothingToCancel;
