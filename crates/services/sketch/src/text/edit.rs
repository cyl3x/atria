//! Editing a text: a plain machine over a `String`, its selection and its layout.

use std::ops::Range;
use std::sync::Arc;

use kurbo::{Point, Rect};
use parley::{Affinity, Cursor, Selection};
use unicode_segmentation::UnicodeSegmentation;

use super::layout::{Fonts, TextLayout};
use super::{MAX_CHARS, Placement};

/// Where a key moves the caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Motion {
    Left,
    Right,
    /// The visual line above.
    Up,
    /// The visual line below.
    Down,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    TextStart,
    TextEnd,
}

/// A change to the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit<'a> {
    /// The grapheme cluster before the caret, or the selection.
    Backspace,
    /// The grapheme cluster after the caret, or the selection.
    Delete,
    /// The word before the caret, or the selection.
    BackspaceWord,
    /// Typed text: replaces the selection; control characters, newlines and tabs are left out.
    Insert(&'a str),
    /// A newline, replacing the selection.
    Newline,
}

/// A text being edited, with its selection.
#[derive(Debug)]
pub(crate) struct Editor {
    size: f64,
    text: String,
    selection: Selection,
    layout: Arc<TextLayout>,
}

impl Editor {
    /// An editor over `text` (bounded as a layout bounds it), the caret at its end.
    pub(crate) fn new(fonts: &mut Fonts, text: &str, size: f64) -> Self {
        let layout = fonts.layout(text, size);
        let text = layout.text().to_owned();
        let selection = layout.selection_at(text.len());
        Self {
            size,
            text,
            selection,
            layout,
        }
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    #[cfg(test)]
    pub(crate) fn layout(&self) -> &Arc<TextLayout> {
        &self.layout
    }

    /// The selected bytes of the text; empty at the caret.
    pub(crate) fn selected(&self) -> Range<usize> {
        self.selection.text_range()
    }

    /// The caret's byte index.
    pub(crate) fn caret(&self) -> usize {
        self.selection.focus().index()
    }

    /// The font size changes the layout, not the text or the selection.
    pub(crate) fn set_size(&mut self, fonts: &mut Fonts, size: f64) {
        self.size = size;
        self.relayout(fonts, self.selection.anchor().index(), self.caret());
    }

    /// The caret in layout space; `None` while a range is selected.
    pub(crate) fn caret_rect(&self, place: &Placement) -> Option<Rect> {
        self.selected()
            .is_empty()
            .then(|| self.layout.caret(&self.selection.focus(), place))
    }

    /// The selection's rectangles in layout space, one per line.
    pub(crate) fn highlight(&self, place: &Placement) -> Vec<Rect> {
        if self.selected().is_empty() {
            return Vec::new();
        }
        self.layout.highlight(&self.selection, place)
    }

    pub(crate) fn select_all(&mut self) {
        self.select(0, self.text.len());
    }

    /// Moves the caret; with `extend` the anchor stays.
    pub(crate) fn motion(&mut self, motion: Motion, extend: bool) {
        let layout = &self.layout.layout;
        let selection = &self.selection;
        let moved = match motion {
            Motion::Left => selection.previous_visual(layout, extend),
            Motion::Right => selection.next_visual(layout, extend),
            Motion::Up => selection.previous_line(layout, extend),
            Motion::Down => selection.next_line(layout, extend),
            Motion::WordLeft => selection.previous_visual_word(layout, extend),
            Motion::WordRight => selection.next_visual_word(layout, extend),
            Motion::LineStart => selection.hard_line_start(layout, extend),
            Motion::LineEnd => selection.hard_line_end(layout, extend),
            Motion::TextStart => self.to_index(0, extend),
            Motion::TextEnd => self.to_index(self.text.len(), extend),
        };
        self.set(moved);
    }

    /// Changes the text; the layout is made again.
    pub(crate) fn edit(&mut self, fonts: &mut Fonts, edit: Edit<'_>) {
        let selected = self.selected();
        let caret = self.caret();
        let (range, insert) = match edit {
            Edit::Backspace if selected.is_empty() => (self.before(caret), String::new()),
            Edit::Delete if selected.is_empty() => (self.after(caret), String::new()),
            Edit::BackspaceWord if selected.is_empty() => {
                let start = self
                    .selection
                    .focus()
                    .previous_logical_word(&self.layout.layout)
                    .index();
                (self.snap(start)..caret, String::new())
            }
            Edit::Backspace | Edit::Delete | Edit::BackspaceWord => (selected, String::new()),
            Edit::Insert(typed) => (selected, typed.to_owned()),
            Edit::Newline => (selected, "\n".to_owned()),
        };
        let removed = self
            .text
            .get(range.clone())
            .map_or(0, |cut| cut.chars().count());
        let kept = self.text.chars().count().saturating_sub(removed);
        let room = MAX_CHARS.saturating_sub(kept);
        let insert: String = match edit {
            Edit::Newline => insert.chars().take(room).collect(),
            _ => atria_core::bounded(insert, room)
                .chars()
                .filter(|c| !matches!(c, '\n' | '\t'))
                .collect(),
        };
        if range.is_empty() && insert.is_empty() {
            return;
        }
        let at = range.start + insert.len();
        self.text.replace_range(range, &insert);
        self.relayout(fonts, at, at);
    }

    /// A press at `point` (layout space): `clicks` 1 places the caret, 2 selects the word, 3 the
    /// line; `extend` (Shift) extends the selection instead of placing the caret.
    pub(crate) fn click(&mut self, point: Point, place: &Placement, clicks: u8, extend: bool) {
        let (x, y) = Self::text_space(point, place);
        let layout = &self.layout.layout;
        let selection = match clicks {
            0 | 1 if extend => self.selection.shift_click_extension(layout, x, y),
            0 | 1 => Selection::from_point(layout, x, y),
            2 => Selection::word_from_point(layout, x, y),
            _ => Selection::hard_line_from_point(layout, x, y),
        };
        self.set(selection);
    }

    /// The pointer moved with the button down.
    pub(crate) fn drag(&mut self, point: Point, place: &Placement) {
        let (x, y) = Self::text_space(point, place);
        self.set(self.selection.extend_to_point(&self.layout.layout, x, y));
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "parley's coordinates are f32"
    )]
    fn text_space(point: Point, place: &Placement) -> (f32, f32) {
        let point = place.to_text(point);
        (point.x as f32, point.y as f32)
    }

    fn to_index(&self, index: usize, extend: bool) -> Selection {
        let focus = Cursor::from_byte_index(&self.layout.layout, index, Affinity::Downstream);
        if extend {
            self.selection.extend(focus)
        } else {
            focus.into()
        }
    }

    fn select(&mut self, anchor: usize, focus: usize) {
        let layout = &self.layout.layout;
        self.selection = Selection::new(
            Cursor::from_byte_index(layout, anchor, Affinity::Downstream),
            Cursor::from_byte_index(layout, focus, Affinity::Downstream),
        );
    }

    /// Takes a selection from the layout's movement; both ends sit on grapheme boundaries.
    fn set(&mut self, selection: Selection) {
        let (anchor, focus) = (selection.anchor().index(), selection.focus().index());
        let (snapped_anchor, snapped_focus) = (self.snap(anchor), self.snap(focus));
        let empty_but_apart = anchor == focus && !selection.is_collapsed();
        if (anchor, focus) == (snapped_anchor, snapped_focus) && !empty_but_apart {
            self.selection = selection;
        } else {
            self.select(snapped_anchor, snapped_focus);
        }
    }

    fn relayout(&mut self, fonts: &mut Fonts, anchor: usize, focus: usize) {
        self.layout = fonts.layout(&self.text, self.size);
        self.text.clone_from(&self.layout.text().to_owned());
        let (anchor, focus) = (self.snap(anchor), self.snap(focus));
        self.select(anchor, focus);
    }

    /// The grapheme boundary at or before `index`.
    fn snap(&self, index: usize) -> usize {
        if index >= self.text.len() {
            return self.text.len();
        }
        self.text
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .take_while(|start| *start <= index)
            .last()
            .unwrap_or(0)
    }

    fn before(&self, index: usize) -> Range<usize> {
        let end = self.snap(index);
        let start = self
            .text
            .get(..end)
            .and_then(|head| head.grapheme_indices(true).next_back())
            .map_or(end, |(start, _)| start);
        start..end
    }

    fn after(&self, index: usize) -> Range<usize> {
        let start = self.snap(index);
        let end = self
            .text
            .get(start..)
            .and_then(|tail| tail.graphemes(true).next())
            .map_or(start, |cluster| start + cluster.len());
        start..end
    }
}

#[cfg(test)]
#[expect(
    clippy::string_slice,
    reason = "the ranges are the editor's own boundaries"
)]
mod tests {
    use kurbo::Vec2;
    use proptest::prelude::*;

    use super::*;

    fn make(text: &str) -> (Fonts, Editor) {
        let mut fonts = Fonts::new(crate::text::layout::FontSpec::default());
        let editor = Editor::new(&mut fonts, text, 20.0);
        (fonts, editor)
    }

    fn place() -> Placement {
        Placement::new(0.0, 0.0, Vec2::new(1.0, 1.0), 20.0).unwrap()
    }

    fn at(editor: &mut Editor, index: usize) {
        editor.select(index, index);
    }

    fn boundaries(text: &str) -> Vec<usize> {
        text.grapheme_indices(true)
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect()
    }

    const COMBINING: &str = "e\u{301}x";
    const EMOJI: &str = "a\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}b";
    const FLAG: &str = "\u{1F1E9}\u{1F1EA}!";
    const HEBREW: &str = "\u{5E9}\u{5DC}\u{5D5}\u{5DD} ab";

    #[test]
    fn the_caret_starts_at_the_end() {
        let (_, editor) = make("abc");
        assert_eq!(editor.caret(), 3);
        assert!(editor.selected().is_empty());
    }

    #[test]
    fn left_and_right_move_by_a_grapheme_cluster() {
        for text in [COMBINING, EMOJI, FLAG] {
            let (_, mut editor) = make(text);
            let stops = boundaries(text);
            at(&mut editor, 0);
            for stop in &stops[1..] {
                editor.motion(Motion::Right, false);
                assert_eq!(editor.caret(), *stop, "right in {text:?}");
            }
            for stop in stops.iter().rev().skip(1) {
                editor.motion(Motion::Left, false);
                assert_eq!(editor.caret(), *stop, "left in {text:?}");
            }
        }
    }

    #[test]
    fn shift_extends_and_a_plain_move_collapses() {
        let (_, mut editor) = make("hello world");
        at(&mut editor, 0);
        editor.motion(Motion::Right, true);
        editor.motion(Motion::Right, true);
        assert_eq!(editor.selected(), 0..2);
        editor.motion(Motion::Left, true);
        assert_eq!(editor.selected(), 0..1);
        editor.motion(Motion::Right, false);
        assert!(editor.selected().is_empty());
    }

    #[test]
    fn words_lines_and_the_text_ends() {
        let (_, mut editor) = make("one two\nthree four");
        at(&mut editor, 0);
        editor.motion(Motion::WordRight, false);
        assert!(
            editor.caret() >= 3 && editor.caret() <= 4,
            "{}",
            editor.caret()
        );
        editor.motion(Motion::WordLeft, false);
        assert_eq!(editor.caret(), 0);
        at(&mut editor, 10);
        editor.motion(Motion::LineStart, false);
        assert_eq!(editor.caret(), 8);
        editor.motion(Motion::LineEnd, false);
        assert_eq!(editor.caret(), 18);
        editor.motion(Motion::TextStart, false);
        assert_eq!(editor.caret(), 0);
        editor.motion(Motion::TextEnd, true);
        assert_eq!(editor.selected(), 0..18);
    }

    #[test]
    fn up_and_down_move_between_visual_lines() {
        let (_, mut editor) = make("abc\ndef");
        at(&mut editor, 5);
        editor.motion(Motion::Up, false);
        assert!(editor.caret() <= 3, "{}", editor.caret());
        editor.motion(Motion::Down, false);
        assert!(editor.caret() >= 4, "{}", editor.caret());
    }

    #[test]
    fn backspace_and_delete_remove_a_whole_cluster() {
        for (text, cluster) in [(COMBINING, 3), (EMOJI, 18), (FLAG, 8)] {
            let (mut fonts, mut editor) = make(text);
            at(&mut editor, cluster.min(text.len()));
            editor.edit(&mut fonts, Edit::Backspace);
            assert!(boundaries(text).contains(&editor.caret()));
            assert!(text.len() > editor.text().len());
            for boundary in boundaries(editor.text()) {
                assert!(editor.text().is_char_boundary(boundary));
            }
        }
        let (mut fonts, mut editor) = make(EMOJI);
        at(&mut editor, 1);
        editor.edit(&mut fonts, Edit::Delete);
        assert_eq!(editor.text(), "ab");
        let (mut fonts, mut editor) = make(COMBINING);
        editor.edit(&mut fonts, Edit::Backspace);
        assert_eq!(editor.text(), "e\u{301}");
        editor.edit(&mut fonts, Edit::Backspace);
        assert_eq!(editor.text(), "", "the base and its accent go together");
        editor.edit(&mut fonts, Edit::Backspace);
        assert_eq!(editor.text(), "");
    }

    #[test]
    fn the_ends_delete_nothing() {
        let (mut fonts, mut editor) = make("ab");
        editor.edit(&mut fonts, Edit::Delete);
        assert_eq!(editor.text(), "ab");
        at(&mut editor, 0);
        editor.edit(&mut fonts, Edit::Backspace);
        assert_eq!(editor.text(), "ab");
    }

    #[test]
    fn a_selection_is_deleted_whole_and_typing_replaces_it() {
        let (mut fonts, mut editor) = make("hello world");
        editor.select(0, 6);
        editor.edit(&mut fonts, Edit::Delete);
        assert_eq!(editor.text(), "world");
        assert_eq!(editor.caret(), 0);
        editor.select(1, 4);
        editor.edit(&mut fonts, Edit::Insert("X"));
        assert_eq!(editor.text(), "wXd");
        assert_eq!(editor.caret(), 2);
    }

    #[test]
    fn ctrl_backspace_removes_a_word() {
        let (mut fonts, mut editor) = make("one two three");
        editor.edit(&mut fonts, Edit::BackspaceWord);
        assert_eq!(editor.text(), "one two ");
        editor.edit(&mut fonts, Edit::BackspaceWord);
        assert_eq!(editor.text(), "one ");
        editor.select(0, 3);
        editor.edit(&mut fonts, Edit::BackspaceWord);
        assert_eq!(editor.text(), " ");
    }

    #[test]
    fn typing_keeps_printable_text_and_shift_enter_a_newline() {
        let (mut fonts, mut editor) = make("");
        editor.edit(&mut fonts, Edit::Insert("a\nb\tc\u{7}\u{202e}d"));
        assert_eq!(editor.text(), "abcd");
        editor.edit(&mut fonts, Edit::Newline);
        editor.edit(&mut fonts, Edit::Insert("e"));
        assert_eq!(editor.text(), "abcd\ne");
        assert_eq!(editor.layout().layout.len(), 2);
        editor.select(0, 6);
        editor.edit(&mut fonts, Edit::Newline);
        assert_eq!(editor.text(), "\n");
    }

    #[test]
    fn right_to_left_text_edits_and_moves() {
        let (mut fonts, mut editor) = make(HEBREW);
        let stops = boundaries(HEBREW);
        at(&mut editor, 0);
        for _ in 0..stops.len() * 2 {
            editor.motion(Motion::Right, false);
            assert!(stops.contains(&editor.caret()));
        }
        editor.motion(Motion::TextEnd, false);
        editor.edit(&mut fonts, Edit::Backspace);
        assert_eq!(editor.text(), "\u{5E9}\u{5DC}\u{5D5}\u{5DD} a");
        editor.motion(Motion::TextStart, false);
        editor.edit(&mut fonts, Edit::Delete);
        assert!(!editor.text().starts_with('\u{5E9}'));
    }

    #[test]
    fn select_all_selects_everything() {
        let (_, mut editor) = make("a\nb");
        editor.select_all();
        assert_eq!(editor.selected(), 0..3);
        assert!(editor.caret_rect(&place()).is_none());
        assert_eq!(editor.highlight(&place()).len(), 2);
    }

    #[test]
    fn the_text_is_capped() {
        let (mut fonts, mut editor) = make(&"a".repeat(MAX_CHARS - 2));
        editor.edit(&mut fonts, Edit::Insert("bcdefgh"));
        assert_eq!(editor.text().chars().count(), MAX_CHARS);
        assert!(editor.text().ends_with("bc"));
        editor.edit(&mut fonts, Edit::Insert("x"));
        editor.edit(&mut fonts, Edit::Newline);
        assert_eq!(editor.text().chars().count(), MAX_CHARS);
        editor.select_all();
        editor.edit(&mut fonts, Edit::Insert(&"y".repeat(MAX_CHARS * 2)));
        assert_eq!(editor.text().chars().count(), MAX_CHARS);
        let (_, big) = make(&"z".repeat(MAX_CHARS * 5));
        assert_eq!(big.text().chars().count(), MAX_CHARS);
    }

    #[test]
    fn the_mouse_places_selects_and_extends() {
        let (_, mut editor) = make("hello world\nsecond line");
        let place = place();
        let char_width = editor.layout().width() / 12.0;
        let first_line = Point::new(char_width * 7.5, 10.0);
        editor.click(first_line, &place, 1, false);
        assert!(editor.selected().is_empty());
        assert!((6..=8).contains(&editor.caret()), "{}", editor.caret());
        editor.click(first_line, &place, 2, false);
        assert_eq!(&editor.text()[editor.selected()], "world");
        editor.click(first_line, &place, 3, false);
        assert!(editor.text()[editor.selected()].starts_with("hello world"));
        assert!(!editor.text()[editor.selected()].contains("second"));
        editor.click(Point::new(0.5, 10.0), &place, 1, false);
        editor.click(Point::new(char_width * 4.0, 10.0), &place, 1, true);
        assert!(!editor.selected().is_empty());
        editor.click(Point::new(0.5, 10.0), &place, 1, false);
        editor.drag(Point::new(char_width * 3.0, 10.0), &place);
        assert!(
            (2..=4).contains(&editor.selected().len()),
            "{:?}",
            editor.selected()
        );
    }

    #[test]
    fn a_click_is_divided_by_the_scale() {
        let (_, mut editor) = make("abcdefgh");
        let half = Placement::new(0.0, 0.0, Vec2::new(0.5, 0.5), 20.0).unwrap();
        let width = editor.layout().width();
        editor.click(Point::new(width * 0.5 - 0.1, 5.0), &half, 1, false);
        assert!(editor.caret() >= 7, "{}", editor.caret());
        let mirrored = Placement::new(0.0, 0.0, Vec2::new(-1.0, 1.0), 20.0).unwrap();
        editor.click(Point::new(-width + 0.1, 5.0), &mirrored, 1, false);
        assert!(editor.caret() >= 7);
    }

    #[test]
    fn the_caret_rect_follows_the_scale() {
        let (_, mut editor) = make("ab");
        at(&mut editor, 0);
        let tall = Placement::new(5.0, 5.0, Vec2::new(1.0, 3.0), 20.0).unwrap();
        let rect = editor.caret_rect(&tall).unwrap();
        assert_eq!(rect.height(), 58.0);
        assert!((rect.center().x - 5.0).abs() < 0.01);
    }

    #[test]
    fn a_size_change_keeps_the_selection() {
        let (mut fonts, mut editor) = make("hello");
        editor.select(1, 3);
        let before = editor.layout().width();
        editor.set_size(&mut fonts, 40.0);
        assert_eq!(editor.selected(), 1..3);
        assert!(editor.layout().width() > before);
    }

    fn pieces() -> impl Strategy<Value = String> {
        proptest::collection::vec(
            prop_oneof![
                Just("a".to_owned()),
                Just(" ".to_owned()),
                Just("\n".to_owned()),
                Just("e\u{301}".to_owned()),
                Just(EMOJI.to_owned()),
                Just(FLAG.to_owned()),
                Just("\u{5E9}\u{5DC}".to_owned()),
                Just("\u{1F600}".to_owned()),
                Just("\u{1100}\u{1161}\u{11A8}".to_owned()),
                any::<char>().prop_map(String::from),
            ],
            0..12,
        )
        .prop_map(|parts| parts.concat())
    }

    #[derive(Debug, Clone)]
    enum Step {
        Motion(usize, bool),
        Edit(usize, String),
        Click(f64, f64, u8, bool),
        Drag(f64, f64),
        All,
        Size(f64),
    }

    fn steps() -> impl Strategy<Value = Vec<Step>> {
        proptest::collection::vec(
            prop_oneof![
                (0..10_usize, any::<bool>()).prop_map(|(m, e)| Step::Motion(m, e)),
                (0..5_usize, pieces()).prop_map(|(e, t)| Step::Edit(e, t)),
                (-50.0..400.0, -50.0..100.0, 0..5_u8, any::<bool>())
                    .prop_map(|(x, y, c, e)| Step::Click(x, y, c, e)),
                (-50.0..400.0, -50.0..100.0).prop_map(|(x, y)| Step::Drag(x, y)),
                Just(Step::All),
                prop_oneof![Just(f64::NAN), 0.0..200.0].prop_map(Step::Size),
            ],
            0..30,
        )
    }

    const MOTIONS: [Motion; 10] = [
        Motion::Left,
        Motion::Right,
        Motion::Up,
        Motion::Down,
        Motion::WordLeft,
        Motion::WordRight,
        Motion::LineStart,
        Motion::LineEnd,
        Motion::TextStart,
        Motion::TextEnd,
    ];

    proptest! {
        #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

        #[test]
        fn editing_never_panics_splits_a_cluster_or_loses_the_caret(start in pieces(), steps in steps()) {
            let mut fonts = Fonts::new(crate::text::layout::FontSpec::default());
            let mut editor = Editor::new(&mut fonts, &start, 16.0);
            let place = place();
            for step in steps {
                match step {
                    Step::Motion(m, extend) => editor.motion(MOTIONS[m], extend),
                    Step::Edit(kind, text) => {
                        let edit = match kind {
                            0 => Edit::Backspace,
                            1 => Edit::Delete,
                            2 => Edit::BackspaceWord,
                            3 => Edit::Insert(&text),
                            _ => Edit::Newline,
                        };
                        editor.edit(&mut fonts, edit);
                    }
                    Step::Click(x, y, clicks, extend) => editor.click(Point::new(x, y), &place, clicks, extend),
                    Step::Drag(x, y) => editor.drag(Point::new(x, y), &place),
                    Step::All => editor.select_all(),
                    Step::Size(size) => editor.set_size(&mut fonts, size),
                }
                let stops = boundaries(editor.text());
                let range = editor.selected();
                prop_assert!(editor.text().chars().count() <= MAX_CHARS);
                prop_assert!(editor.caret() <= editor.text().len());
                prop_assert!(stops.contains(&editor.caret()), "caret {} in {:?}", editor.caret(), editor.text());
                prop_assert!(stops.contains(&range.start) && stops.contains(&range.end), "{range:?} in {:?}", editor.text());
                prop_assert_eq!(editor.text(), editor.layout().text());
                prop_assert!(editor.highlight(&place).is_empty() || !editor.selected().is_empty());
                prop_assert_eq!(editor.caret_rect(&place).is_some(), editor.selected().is_empty());
            }
        }
    }
}
