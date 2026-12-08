//! Typing a text: starting an edit, the keys and the mouse in it, and what ends it.
//!
//! The text being edited is shown through the document (an existing text, replaced while it is
//! edited) or through [`Model::typing`] (a new one) after every change, so a raster job draws
//! it like any other annotation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kurbo::{Point, Rect, Vec2};

use super::{Adjusted, Interaction, Model, Modifiers, Property, restep};
use crate::document::Element;
use crate::geometry::{Kind, Style};
use crate::select::HIT_SLOP;
use crate::text::edit::{Edit, Editor, Motion};
use crate::text::{self, LINE_HEIGHT, Placement, Text};
use crate::tool::Tool;

/// Presses closer in time than this, and within [`CLICK_SLOP`], are one click count.
const CLICK_CHAIN: Duration = Duration::from_millis(400);
const CLICK_SLOP: f64 = 6.0;

/// Slint's key texts for the keys that move the caret.
const UP: &str = "\u{F700}";
const DOWN: &str = "\u{F701}";
const LEFT: &str = "\u{F702}";
const RIGHT: &str = "\u{F703}";
const HOME: &str = "\u{F729}";
const END: &str = "\u{F72B}";
const BACKSPACE: &str = "\u{8}";
const DELETE: &str = "\u{7f}";
const ESCAPE: &str = "\u{1b}";

/// Counts presses of the left button: 1, 2, 3, then 1 again.
#[derive(Debug, Default)]
pub(super) struct Clicks {
    at: Point,
    when: Option<Instant>,
    count: u8,
}

impl Clicks {
    /// The count of a press; a Shift or Control press (`chained` false) always counts 1.
    pub(super) fn press(&mut self, at: Point, now: Instant, chained: bool) -> u8 {
        let near = self.when.is_some_and(|when| {
            now.saturating_duration_since(when) <= CLICK_CHAIN
                && (at - self.at).hypot2() <= CLICK_SLOP * CLICK_SLOP
        });
        self.count = if chained && near {
            self.count % 3 + 1
        } else {
            1
        };
        self.at = at;
        self.when = Some(now);
        self.count
    }
}

/// A text being typed or edited.
#[derive(Debug)]
pub(super) struct Editing {
    editor: Editor,
    origin: Point,
    scale: Vec2,
    style: Style,
    /// The element being edited and where it is, `None` for a new text.
    existing: Option<(usize, Arc<Element>)>,
    dragging: bool,
    /// The bounds of what is shown of the text.
    shown: Rect,
}

/// What a key does to a text being edited.
enum KeyAction {
    Edit(Edit<'static>),
    Insert(String),
    Move(Motion),
    SelectAll,
    Commit,
    Discard,
    Nothing,
}

fn key_action(text: &str, modifiers: Modifiers) -> KeyAction {
    let Modifiers {
        shift,
        alt,
        control,
    } = modifiers;
    match text {
        ESCAPE => KeyAction::Discard,
        "\n" | "\r" if shift => KeyAction::Edit(Edit::Newline),
        "\n" | "\r" => KeyAction::Commit,
        BACKSPACE if control => KeyAction::Edit(Edit::BackspaceWord),
        BACKSPACE => KeyAction::Edit(Edit::Backspace),
        DELETE => KeyAction::Edit(Edit::Delete),
        LEFT => KeyAction::Move(if control {
            Motion::WordLeft
        } else {
            Motion::Left
        }),
        RIGHT => KeyAction::Move(if control {
            Motion::WordRight
        } else {
            Motion::Right
        }),
        UP => KeyAction::Move(Motion::Up),
        DOWN => KeyAction::Move(Motion::Down),
        HOME => KeyAction::Move(if control {
            Motion::TextStart
        } else {
            Motion::LineStart
        }),
        END => KeyAction::Move(if control {
            Motion::TextEnd
        } else {
            Motion::LineEnd
        }),
        "a" | "A" if control => KeyAction::SelectAll,
        _ if control || alt => KeyAction::Nothing,
        _ => {
            let typed: String = text
                .chars()
                .filter(|c| !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(c))
                .collect();
            if typed.is_empty() {
                KeyAction::Nothing
            } else {
                KeyAction::Insert(typed)
            }
        }
    }
}

impl Model {
    /// Whether a text is being edited.
    pub(crate) fn editing(&self) -> bool {
        matches!(self.interaction, Interaction::Editing(_))
    }

    /// The text being typed when it is a new one, which no document holds yet.
    pub(crate) fn typing(&self) -> Option<Arc<Element>> {
        let Interaction::Editing(edit) = &self.interaction else {
            return None;
        };
        if edit.existing.is_some() {
            return None;
        }
        self.edit_element(edit).map(Arc::new)
    }

    /// The style of the text being edited.
    pub(super) fn edit_style(&self) -> Option<Style> {
        match &self.interaction {
            Interaction::Editing(edit) => Some(edit.style),
            _ => None,
        }
    }

    /// The caret and the highlight of the edit, in layout space; empty rectangles without one.
    pub(super) fn edit_view(&self) -> (Rect, Vec<Rect>) {
        let Interaction::Editing(edit) = &self.interaction else {
            return (Rect::ZERO, Vec::new());
        };
        let Some(place) = Placement::new(edit.origin.x, edit.origin.y, edit.scale, edit.style.size)
        else {
            return (Rect::ZERO, Vec::new());
        };
        (
            edit.editor.caret_rect(&place).unwrap_or(Rect::ZERO),
            edit.editor.highlight(&place),
        )
    }

    fn edit_element(&self, edit: &Editing) -> Option<Element> {
        let text = Text::new(
            &self.fonts,
            edit.editor.text(),
            edit.origin,
            edit.scale,
            edit.style.size,
        );
        Element::new(&Kind::Text(text), edit.style)
    }

    /// A press with the text tool: a new text, its first line centred on the point.
    pub(super) fn begin_text(&mut self, at: Point) {
        let style = self.style_of(Tool::Text);
        let editor = Editor::new(&mut text::lock(&self.fonts), "", style.size);
        self.interaction = Interaction::Editing(Box::new(Editing {
            editor,
            origin: Point::new(at.x, at.y - LINE_HEIGHT * style.size / 2.0),
            scale: Vec2::new(1.0, 1.0),
            style,
            existing: None,
            dragging: false,
            shown: Rect::ZERO,
        }));
        self.refresh_edit();
    }

    /// Edits the text element `id` of the shown document; `false` when it isn't a text.
    pub(super) fn edit_existing(&mut self, id: u64) -> bool {
        let document = self.documents.get(self.canvas);
        let (Some(index), Some(element)) = (document.index_of(id), document.get(id).cloned())
        else {
            return false;
        };
        let Kind::Text(text) = &element.kind else {
            return false;
        };
        let editor = Editor::new(&mut text::lock(&self.fonts), text.content(), text.size);
        self.interaction = Interaction::Editing(Box::new(Editing {
            editor,
            origin: text.origin,
            scale: text.scale,
            style: element.style,
            shown: element.bounds,
            existing: Some((index, element)),
            dragging: false,
        }));
        true
    }

    /// Shows the edit as it is now, and notes the damage.
    pub(super) fn refresh_edit(&mut self) {
        let Interaction::Editing(edit) = &self.interaction else {
            return;
        };
        let Some(mut element) = self.edit_element(edit) else {
            return;
        };
        let Interaction::Editing(edit) = &mut self.interaction else {
            return;
        };
        let before = std::mem::replace(&mut edit.shown, element.bounds);
        let after = element.bounds;
        if let Some((index, original)) = &edit.existing {
            element.id = original.id;
            self.documents
                .get_mut(self.canvas)
                .replace(*index, Arc::new(element));
        }
        self.dirty(before.union(after).inflate(2.0, 2.0));
    }

    /// A left press while a text is edited: inside it places the caret, outside it ends the
    /// edit and starts what the press means.
    pub(super) fn edit_press(&mut self, at: Point, tool: Tool, clicks: u8) {
        let shift = self.modifiers.shift;
        let Interaction::Editing(edit) = &mut self.interaction else {
            return;
        };
        let inside = edit.shown.inflate(HIT_SLOP, HIT_SLOP).contains(at);
        let place = Placement::new(edit.origin.x, edit.origin.y, edit.scale, edit.style.size);
        match place {
            Some(place) if inside => {
                edit.editor.click(at, &place, clicks, shift);
                edit.dragging = true;
            }
            _ => {
                self.commit_edit();
                self.begin(tool, at);
            }
        }
    }

    /// The pointer moved while a text is edited.
    pub(super) fn edit_moved(&mut self, at: Point) {
        let Interaction::Editing(edit) = &mut self.interaction else {
            return;
        };
        if !edit.dragging {
            return;
        }
        if let Some(place) =
            Placement::new(edit.origin.x, edit.origin.y, edit.scale, edit.style.size)
        {
            edit.editor.drag(at, &place);
        }
    }

    /// The button went up: the drag of a selection ends.
    pub(super) fn edit_released(&mut self) {
        if let Interaction::Editing(edit) = &mut self.interaction {
            edit.dragging = false;
        }
    }

    /// A key while a text is edited; `false` when none is.
    pub(crate) fn key(&mut self, text: &str, modifiers: Modifiers) -> bool {
        if !self.editing() {
            return false;
        }
        match key_action(text, modifiers) {
            KeyAction::Discard => {
                self.cancel_interaction();
            }
            KeyAction::Commit => self.commit_edit(),
            KeyAction::Nothing => {}
            action => {
                let fonts = Arc::clone(&self.fonts);
                let Interaction::Editing(edit) = &mut self.interaction else {
                    return false;
                };
                match action {
                    KeyAction::Edit(change) => {
                        edit.editor.edit(&mut text::lock(&fonts), change);
                    }
                    KeyAction::Insert(typed) => {
                        edit.editor
                            .edit(&mut text::lock(&fonts), Edit::Insert(&typed));
                    }
                    KeyAction::Move(motion) => edit.editor.motion(motion, modifiers.shift),
                    KeyAction::SelectAll => edit.editor.select_all(),
                    KeyAction::Commit | KeyAction::Discard | KeyAction::Nothing => {}
                }
                self.refresh_edit();
            }
        }
        true
    }

    /// Ends the edit and keeps what was typed: a new text is inserted unless it is empty, an
    /// existing one is updated, or removed when emptied.
    pub(crate) fn commit_edit(&mut self) {
        if !self.editing() {
            return;
        }
        let Interaction::Editing(edit) =
            std::mem::replace(&mut self.interaction, Interaction::Idle)
        else {
            return;
        };
        let content = edit.editor.text().to_owned();
        let kind = Kind::Text(Text::new(
            &self.fonts,
            &content,
            edit.origin,
            edit.scale,
            edit.style.size,
        ));
        let damage = edit.shown.inflate(2.0, 2.0);
        match edit.existing {
            None if content.is_empty() => {}
            None => self.insert(&kind, edit.style),
            Some((index, original)) => {
                let document = self.documents.get_mut(self.canvas);
                if content.is_empty() {
                    document.replace(index, Arc::clone(&original));
                    let removed = document.remove_where(|element| element.id == original.id);
                    self.dirty_all(removed.into_iter().map(|b| b.inflate(2.0, 2.0)));
                } else if kind == original.kind && edit.style == original.style {
                    document.replace(index, original);
                } else {
                    document.record_update(vec![(index, original)]);
                }
            }
        }
        self.dirty(damage);
        self.refresh_selection();
    }

    /// Ends the edit and drops what was typed.
    pub(super) fn discard_edit(&mut self, edit: &Editing) {
        if let Some((index, original)) = &edit.existing {
            self.documents
                .get_mut(self.canvas)
                .replace(*index, Arc::clone(original));
        }
        self.dirty(edit.shown.inflate(2.0, 2.0));
    }

    /// Steps `property` of the text being edited.
    pub(super) fn step_edit(&mut self, property: Property, steps: i32) -> Option<(Adjusted, bool)> {
        let fonts = Arc::clone(&self.fonts);
        let Interaction::Editing(edit) = &mut self.interaction else {
            return None;
        };
        let (style, adjusted, hit_stop) =
            restep(&self.options, Tool::Text, edit.style, property, steps)?;
        edit.style = style;
        if property == Property::Size {
            edit.editor.set_size(&mut text::lock(&fonts), style.size);
        }
        self.refresh_edit();
        Some((adjusted, hit_stop))
    }

    /// Sets whether the text being edited has a background.
    pub(super) fn fill_edit(&mut self, filled: bool) -> Option<Adjusted> {
        let Interaction::Editing(edit) = &mut self.interaction else {
            return None;
        };
        edit.style.filled = filled;
        let default = filled == self.options.tool(Tool::Text).filled;
        self.refresh_edit();
        Some(Adjusted {
            property: Property::Background,
            value: f64::from(u8::from(filled)),
            default,
        })
    }

    /// Recolours the text being edited.
    pub(super) fn colour_edit(&mut self, rgb: [u8; 3], opacity: f64) {
        if let Interaction::Editing(edit) = &mut self.interaction {
            edit.style.rgb = rgb;
            edit.style.opacity = opacity;
            self.refresh_edit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Action, Button};
    use super::*;
    use crate::options::Options;

    const NONE: [&str; 0] = [];

    struct Typist {
        model: Model,
        now: Instant,
    }

    impl Typist {
        fn new() -> Self {
            let mut model = Model::new(Options::default());
            model.set_tool(Tool::Text);
            Self {
                model,
                now: Instant::now(),
            }
        }

        /// A click with the left button, `gap` after the last event.
        fn click(&mut self, x: f64, y: f64, gap: u64) {
            self.now += Duration::from_millis(gap);
            let at = Point::new(x, y);
            for action in [Action::Down, Action::Up] {
                self.model
                    .pointer(action, Button::Left, at, Modifiers::default(), self.now);
            }
        }

        fn type_text(&mut self, text: &str) {
            for c in text.chars() {
                self.model.key(&c.to_string(), Modifiers::default());
            }
        }

        fn key(&mut self, text: &str, shift: bool, control: bool) {
            let modifiers = Modifiers {
                shift,
                control,
                alt: false,
            };
            self.model.key(text, modifiers);
        }

        fn texts(&self) -> Vec<String> {
            self.model
                .document_ref(self.model.canvas)
                .elements()
                .iter()
                .filter_map(|element| match &element.kind {
                    Kind::Text(text) => Some(text.content().to_owned()),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn a_text_is_typed_committed_and_undone_as_one_step() {
        let mut typist = Typist::new();
        typist.click(100.0, 100.0, 1000);
        assert!(typist.model.editing());
        typist.type_text("hi");
        assert!(
            typist.model.typing().is_some(),
            "a new text shows through the typing element"
        );
        assert_eq!(typist.texts(), NONE);
        typist.key("\n", false, false);
        assert!(!typist.model.editing());
        assert_eq!(typist.texts(), ["hi"]);
        assert!(typist.model.typing().is_none());
        typist.model.undo();
        assert_eq!(typist.texts(), NONE);
        typist.model.redo();
        assert_eq!(typist.texts(), ["hi"]);
    }

    #[test]
    fn the_system_fonts_load_with_the_first_text() {
        let mut typist = Typist::new();
        assert!(!text::lock(&typist.model.fonts).has_system());
        typist.click(100.0, 100.0, 1000);
        assert!(text::lock(&typist.model.fonts).has_system());
    }

    #[test]
    fn the_first_line_is_centred_on_the_press() {
        let mut typist = Typist::new();
        typist.click(100.0, 100.0, 1000);
        typist.type_text("x");
        let element = typist.model.typing().expect("a text");
        let size = element.style.size;
        assert!((element.bounds.y0 - (100.0 - 1.25 * size / 2.0)).abs() < 0.01);
        assert!((element.bounds.x0 - 100.0).abs() < 1e-9);
    }

    #[test]
    fn an_empty_text_makes_nothing_and_escape_drops_what_was_typed() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.key("\n", false, false);
        assert_eq!(typist.texts(), NONE);
        assert!(!typist.model.editing());
        assert_eq!(typist.model.document_ref(typist.model.canvas).undoable(), 0);
        typist.click(50.0, 50.0, 1000);
        typist.type_text("gone");
        typist.key("\u{1b}", false, false);
        assert_eq!(typist.texts(), NONE);
        assert!(!typist.model.editing());
        assert_eq!(typist.model.document_ref(typist.model.canvas).undoable(), 0);
    }

    #[test]
    fn a_press_outside_commits_and_starts_the_next_text() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("one");
        typist.click(400.0, 300.0, 1000);
        assert_eq!(typist.texts(), ["one"]);
        assert!(typist.model.editing());
        typist.type_text("two");
        typist.model.set_tool(Tool::Select);
        assert_eq!(typist.texts(), ["one", "two"], "a tool switch commits");
        assert!(!typist.model.editing());
    }

    #[test]
    fn a_press_inside_places_the_caret_and_a_drag_selects() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("hello world");
        let bounds = typist.model.typing().expect("a text").bounds;
        let y = bounds.center().y;
        typist.click(bounds.x0 + 1.0, y, 1000);
        assert!(typist.model.editing(), "inside the box the press edits");
        assert_eq!(typist.model.edit_view().1.len(), 0);
        typist.now += Duration::from_millis(1000);
        let modifiers = Modifiers::default();
        typist.model.pointer(
            Action::Down,
            Button::Left,
            Point::new(bounds.x0 + 1.0, y),
            modifiers,
            typist.now,
        );
        typist.model.pointer(
            Action::Move,
            Button::Other,
            Point::new(bounds.x1 - 1.0, y),
            modifiers,
            typist.now,
        );
        typist.model.pointer(
            Action::Up,
            Button::Left,
            Point::new(bounds.x1 - 1.0, y),
            modifiers,
            typist.now,
        );
        assert!(
            !typist.model.edit_view().1.is_empty(),
            "the drag selected a range"
        );
        typist.key("\u{8}", false, false);
        assert!(
            typist
                .model
                .typing()
                .is_some_and(|e| matches!(&e.kind, Kind::Text(t) if t.content().is_empty()))
        );
    }

    fn select_text(typist: &mut Typist) -> u64 {
        typist.key("\n", false, false);
        typist.model.set_tool(Tool::Select);
        let element = Arc::clone(&typist.model.document_ref(typist.model.canvas).elements()[0]);
        let at = element.bounds.center();
        typist.click(at.x, at.y, 1000);
        assert_eq!(typist.model.selection, [element.id]);
        element.id
    }

    #[test]
    fn a_double_click_on_the_selected_text_edits_it_and_the_change_is_one_step() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("abc");
        let id = select_text(&mut typist);
        let at = typist
            .model
            .document_ref(typist.model.canvas)
            .get(id)
            .expect("it")
            .bounds
            .center();
        typist.click(at.x, at.y, 100);
        assert!(
            typist.model.editing(),
            "the second click of a double click edits"
        );
        typist.type_text("d");
        assert_eq!(typist.texts(), ["abcd"], "the document shows the edit");
        typist.key("\n", false, false);
        assert_eq!(typist.model.document_ref(typist.model.canvas).undoable(), 2);
        typist.model.undo();
        assert_eq!(typist.texts(), ["abc"]);
        typist.model.redo();
        assert_eq!(typist.texts(), ["abcd"]);
    }

    #[test]
    fn an_unchanged_edit_records_nothing_and_an_emptied_text_is_removed_and_comes_back() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("abc");
        let id = select_text(&mut typist);
        let steps = typist.model.document_ref(typist.model.canvas).undoable();
        assert!(typist.model.edit_existing(id));
        typist.key("\n", false, false);
        assert_eq!(
            typist.model.document_ref(typist.model.canvas).undoable(),
            steps
        );
        assert!(typist.model.edit_existing(id));
        typist.key("a", false, true);
        typist.key("\u{8}", false, false);
        typist.key("\n", false, false);
        assert_eq!(typist.texts(), NONE);
        typist.model.undo();
        assert_eq!(typist.texts(), ["abc"]);
    }

    #[test]
    fn escape_on_an_edited_text_keeps_the_original() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("abc");
        let id = select_text(&mut typist);
        assert!(typist.model.edit_existing(id));
        typist.type_text("zzz");
        typist.key("\u{1b}", false, false);
        assert_eq!(typist.texts(), ["abc"]);
    }

    #[test]
    fn keys_move_select_and_delete_and_undo_is_ignored_while_typing() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("one two");
        typist.key("\u{8}", false, true);
        typist.key("\n", true, false);
        typist.type_text("x");
        assert_eq!(
            typist.model.typing().map(|e| e.bounds.height() > 30.0),
            Some(true),
            "two lines"
        );
        typist.key("\u{F702}", false, false);
        typist.key("\u{F702}", true, false);
        assert_ne!(typist.model.edit_view().1.len(), 0);
        typist.key("a", false, true);
        assert_ne!(typist.model.edit_view().1.len(), 0);
        typist.model.undo();
        assert!(typist.model.editing(), "undo does nothing while typing");
        typist.key("x", false, true);
        typist.key("\u{F72B}", false, false);
        typist.key("\u{7f}", false, false);
        typist.key("\n", false, false);
        assert_eq!(typist.texts(), ["one \nx"]);
    }

    #[test]
    fn a_hostile_paste_of_keys_is_capped() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.model.key(&"w".repeat(10_000), Modifiers::default());
        typist.key("\n", false, false);
        assert_eq!(typist.texts()[0].chars().count(), text::MAX_CHARS);
        typist.model.key("a", Modifiers::default());
    }

    #[test]
    fn scroll_and_fill_and_colour_change_the_text_being_typed_not_the_tool() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("abc");
        let tool_size = typist.model.props(Tool::Text).size;
        let width = typist.model.typing().expect("a text").bounds.width();
        let (adjusted, _) = typist.model.step(Property::Size, 4).expect("a size");
        assert_eq!(adjusted.property, Property::Size);
        assert_eq!(typist.model.props(Tool::Text).size, tool_size);
        assert!(typist.model.typing().expect("a text").bounds.width() > width);
        assert_eq!(typist.model.snapshot().size, adjusted.value);
        let filled = typist.model.set_filled(true).expect("a background");
        assert_eq!(filled.property, Property::Background);
        assert!(typist.model.typing().expect("a text").style.filled);
        assert!(!typist.model.props(Tool::Text).filled);
        typist.model.set_color([1, 2, 3], 0.5);
        let style = typist.model.typing().expect("a text").style;
        assert_eq!((style.rgb, style.opacity), ([1, 2, 3], 0.5));
        let view = typist.model.snapshot();
        assert!(view.editing_text && view.filled && view.rgb == [1, 2, 3]);
        assert!(view.caret.width() > 0.0);
    }

    #[test]
    fn a_text_is_erased_and_selected_by_its_box() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("abc");
        typist.key("\n", false, false);
        let bounds = typist.model.document_ref(typist.model.canvas).elements()[0].bounds;
        typist.model.set_tool(Tool::Eraser);
        let modifiers = Modifiers::default();
        let at = bounds.center();
        typist
            .model
            .pointer(Action::Down, Button::Left, at, modifiers, typist.now);
        typist
            .model
            .pointer(Action::Up, Button::Left, at, modifiers, typist.now);
        assert_eq!(typist.texts(), NONE);
    }

    #[test]
    fn a_handle_stretches_a_text_and_shift_scales_it_evenly() {
        let mut typist = Typist::new();
        typist.click(50.0, 50.0, 1000);
        typist.type_text("abc");
        let id = select_text(&mut typist);
        let scale_of = |typist: &Typist| match &typist
            .model
            .document_ref(typist.model.canvas)
            .get(id)
            .expect("it")
            .kind
        {
            Kind::Text(text) => text.scale,
            _ => Vec2::ZERO,
        };
        let bounds = typist
            .model
            .document_ref(typist.model.canvas)
            .get(id)
            .expect("it")
            .bounds;
        let outline = bounds.inflate(crate::select::OUTLINE_GAP, crate::select::OUTLINE_GAP);
        let grab = Point::new(outline.x1, outline.y1);
        let drag = |typist: &mut Typist, shift: bool| {
            let modifiers = Modifiers {
                shift,
                ..Modifiers::default()
            };
            let target = Point::new(grab.x + bounds.width(), grab.y);
            typist.now += Duration::from_millis(1000);
            typist
                .model
                .pointer(Action::Down, Button::Left, grab, modifiers, typist.now);
            typist
                .model
                .pointer(Action::Move, Button::Other, target, modifiers, typist.now);
            typist.model.flush();
            typist
                .model
                .pointer(Action::Up, Button::Left, target, modifiers, typist.now);
        };
        drag(&mut typist, false);
        let stretched = scale_of(&typist);
        assert!(
            stretched.x > 1.5 && (stretched.y - 1.0).abs() < 1e-6,
            "{stretched:?}"
        );
        typist.model.undo();
        assert_eq!(scale_of(&typist), Vec2::new(1.0, 1.0));
        typist.model.redo();
        typist.model.set_tool(Tool::Select);
        let id_again = typist.model.document_ref(typist.model.canvas).elements()[0].id;
        assert_eq!(id_again, id);
    }

    #[test]
    fn a_click_count_chains_within_the_time_and_the_slop_and_shift_or_control_makes_it_one() {
        let mut clicks = Clicks::default();
        let start = Instant::now();
        let at = Point::new(10.0, 10.0);
        assert_eq!(clicks.press(at, start, true), 1);
        assert_eq!(
            clicks.press(at, start + Duration::from_millis(100), true),
            2
        );
        assert_eq!(
            clicks.press(at, start + Duration::from_millis(200), true),
            3
        );
        assert_eq!(
            clicks.press(at, start + Duration::from_millis(300), true),
            1,
            "the cycle"
        );
        assert_eq!(
            clicks.press(at, start + Duration::from_millis(400), false),
            1
        );
        assert_eq!(
            clicks.press(at, start + Duration::from_millis(500), true),
            2
        );
        assert_eq!(
            clicks.press(
                Point::new(30.0, 10.0),
                start + Duration::from_millis(600),
                true
            ),
            1,
            "too far"
        );
        assert_eq!(
            clicks.press(
                Point::new(30.0, 10.0),
                start + Duration::from_millis(1600),
                true
            ),
            1,
            "too late"
        );
    }
}
