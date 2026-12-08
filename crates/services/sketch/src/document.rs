//! A document: the annotations in z-order and the history that undoes them.

use std::collections::VecDeque;
use std::sync::Arc;

use kurbo::{Point, Rect};

use crate::geometry::{self, FillRule, Kind, Style};
use crate::text::Text;

/// The entries a document keeps to undo.
pub(crate) const HISTORY_LIMIT: usize = 256;

/// One annotation, with what drawing and hit tests need computed once.
#[derive(Debug)]
pub(crate) struct Element {
    /// Set by the document that takes the element; ascending in the z-order.
    pub id: u64,
    pub kind: Kind,
    pub style: Style,
    pub bounds: Rect,
    pub rule: FillRule,
    pub contours: Vec<Vec<Point>>,
    pub path: Option<tiny_skia::Path>,
}

impl Element {
    /// `None` when nothing would be drawn.
    pub(crate) fn new(kind: &Kind, style: Style) -> Option<Self> {
        if let Kind::Text(text) = kind {
            return Self::text(kind, text, style);
        }
        let outline = geometry::outline(kind, &style);
        let bounds = outline.bounds()?;
        let path = crate::raster::path_of(&outline);
        Some(Self {
            id: 0,
            kind: kind.clone(),
            style,
            bounds,
            rule: outline.rule,
            contours: geometry::contours(&outline),
            path,
        })
    }
}

impl Element {
    /// A text: its box is the layout's, and a hit is anywhere in the box.
    fn text(kind: &Kind, text: &Text, style: Style) -> Option<Self> {
        let background = style.filled.then_some(style.roundness.clamp(0.0, 1.0));
        let bounds =
            text.placement()?
                .bounds(text.layout.width(), text.layout.height(), background);
        bounds.is_finite().then(|| Self {
            id: 0,
            kind: kind.clone(),
            style: Style {
                size: text.size,
                ..style
            },
            bounds,
            rule: FillRule::NonZero,
            contours: vec![vec![
                Point::new(bounds.x0, bounds.y0),
                Point::new(bounds.x1, bounds.y0),
                Point::new(bounds.x1, bounds.y1),
                Point::new(bounds.x0, bounds.y1),
            ]],
            path: None,
        })
    }

    /// The element with `kind` in the same style and place in the z-order.
    pub(crate) fn with_kind(&self, kind: &Kind) -> Option<Self> {
        let mut made = Self::new(kind, self.style)?;
        made.id = self.id;
        Some(made)
    }

    /// The element drawn in `style`, in the same place in the z-order.
    pub(crate) fn with_style(&self, style: Style) -> Option<Self> {
        let kind = match &self.kind {
            Kind::Text(text) if (text.size - style.size).abs() > f64::EPSILON => {
                Kind::Text(text.with_size(style.size))
            }
            kind => kind.clone(),
        };
        let mut made = Self::new(&kind, style)?;
        made.id = self.id;
        Some(made)
    }
}

/// What a step of the history did, which undoes it.
#[derive(Debug, Clone)]
enum Entry {
    /// Elements went in at these indices, ascending.
    Insert(Vec<usize>),
    /// Elements came out of these indices, ascending.
    Remove(Vec<(usize, Arc<Element>)>),
    /// The elements at these indices were swapped for these; applying it swaps them back.
    Update(Vec<(usize, Arc<Element>)>),
}

#[derive(Debug, Default)]
pub(crate) struct Document {
    elements: Vec<Arc<Element>>,
    undo: VecDeque<Entry>,
    redo: Vec<Entry>,
    shared: Option<Arc<[Arc<Element>]>>,
    next_id: u64,
}

impl Document {
    pub(crate) fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Whether nothing was ever drawn on it: no annotation and no history.
    pub(crate) fn is_pristine(&self) -> bool {
        self.elements.is_empty() && self.undo.is_empty() && self.redo.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.elements.len()
    }

    pub(crate) fn elements(&self) -> &[Arc<Element>] {
        &self.elements
    }

    /// The index of the element with `id`.
    pub(crate) fn index_of(&self, id: u64) -> Option<usize> {
        self.elements.binary_search_by_key(&id, |e| e.id).ok()
    }

    pub(crate) fn get(&self, id: u64) -> Option<&Arc<Element>> {
        self.elements.get(self.index_of(id)?)
    }

    /// Puts `element` at `at` without a step of the history: a live edit that `record_update`
    /// or `replace` again ends. An index outside the document does nothing.
    pub(crate) fn replace(&mut self, at: usize, element: Arc<Element>) {
        if let Some(slot) = self.elements.get_mut(at) {
            *slot = element;
            self.shared = None;
        }
    }

    /// Restyles the elements with `ids` as one step; `change` gives an element's new style, or
    /// `None` to leave it. The bounds of what left and what came.
    pub(crate) fn restyle(
        &mut self,
        ids: &[u64],
        mut change: impl FnMut(&Element) -> Option<Style>,
    ) -> Vec<Rect> {
        let mut changes = Vec::new();
        for id in ids {
            let Some(at) = self.index_of(*id) else {
                continue;
            };
            let Some(old) = self.elements.get(at) else {
                continue;
            };
            let Some(style) = change(old).filter(|style| *style != old.style) else {
                continue;
            };
            if let Some(new) = old.with_style(style) {
                changes.push((at, Arc::new(new)));
            }
        }
        self.update(changes)
    }

    /// Records as one step that the elements now in the document replaced `previous`, the
    /// elements that were at those indices.
    pub(crate) fn record_update(&mut self, previous: Vec<(usize, Arc<Element>)>) {
        if !previous.is_empty() {
            self.record(Entry::Update(previous));
        }
    }

    /// Swaps `changes` in as one step; the bounds of what left and what came.
    pub(crate) fn update(&mut self, changes: Vec<(usize, Arc<Element>)>) -> Vec<Rect> {
        let mut bounds = Vec::with_capacity(changes.len() * 2);
        let mut previous = Vec::with_capacity(changes.len());
        for (at, element) in changes {
            if let Some(old) = self.elements.get(at).cloned() {
                bounds.push(old.bounds);
                bounds.push(element.bounds);
                self.replace(at, element);
                previous.push((at, old));
            }
        }
        self.record_update(previous);
        bounds
    }

    /// The elements as a job takes them; the same `Arc` until the document changes.
    pub(crate) fn snapshot(&mut self) -> Arc<[Arc<Element>]> {
        Arc::clone(
            self.shared
                .get_or_insert_with(|| Arc::from(self.elements.clone())),
        )
    }

    #[cfg(test)]
    pub(crate) fn undoable(&self) -> usize {
        self.undo.len()
    }

    fn record(&mut self, entry: Entry) {
        if self.undo.len() >= HISTORY_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(entry);
        self.redo.clear();
    }

    /// Adds `element` on top.
    pub(crate) fn insert(&mut self, mut element: Element) -> Rect {
        self.next_id += 1;
        element.id = self.next_id;
        let bounds = element.bounds;
        self.elements.push(Arc::new(element));
        self.shared = None;
        self.record(Entry::Insert(vec![self.elements.len() - 1]));
        bounds
    }

    /// Removes the elements whose ids `hit` accepts, as one step; their bounds.
    pub(crate) fn remove_where(&mut self, mut hit: impl FnMut(&Element) -> bool) -> Vec<Rect> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.elements.len());
        for (at, element) in std::mem::take(&mut self.elements).into_iter().enumerate() {
            if hit(&element) {
                removed.push((at, element));
            } else {
                kept.push(element);
            }
        }
        self.elements = kept;
        if removed.is_empty() {
            return Vec::new();
        }
        self.shared = None;
        let bounds = removed.iter().map(|(_, element)| element.bounds).collect();
        self.record(Entry::Remove(removed));
        bounds
    }

    /// Removes everything, as one step; the bounds of what was there.
    pub(crate) fn clear(&mut self) -> Vec<Rect> {
        self.remove_where(|_| true)
    }

    /// Applies an entry and returns the one that undoes it, and the bounds it changed.
    fn apply(&mut self, entry: Entry) -> (Entry, Vec<Rect>) {
        self.shared = None;
        match entry {
            Entry::Insert(indices) => {
                let mut removed = Vec::with_capacity(indices.len());
                for at in indices.into_iter().rev() {
                    if at < self.elements.len() {
                        removed.push((at, self.elements.remove(at)));
                    }
                }
                removed.reverse();
                let bounds = removed.iter().map(|(_, element)| element.bounds).collect();
                (Entry::Remove(removed), bounds)
            }
            Entry::Remove(removed) => {
                let mut indices = Vec::with_capacity(removed.len());
                let mut bounds = Vec::with_capacity(removed.len());
                for (at, element) in removed {
                    let at = at.min(self.elements.len());
                    bounds.push(element.bounds);
                    self.elements.insert(at, element);
                    indices.push(at);
                }
                (Entry::Insert(indices), bounds)
            }
            Entry::Update(mut swapped) => {
                let mut bounds = Vec::with_capacity(swapped.len() * 2);
                for (at, element) in &mut swapped {
                    if let Some(slot) = self.elements.get_mut(*at) {
                        bounds.push(slot.bounds);
                        bounds.push(element.bounds);
                        std::mem::swap(slot, element);
                    }
                }
                (Entry::Update(swapped), bounds)
            }
        }
    }

    /// Takes back the last step; the bounds that changed, `None` with nothing to undo.
    pub(crate) fn undo(&mut self) -> Option<Vec<Rect>> {
        let entry = self.undo.pop_back()?;
        let (inverse, bounds) = self.apply(entry);
        self.redo.push(inverse);
        Some(bounds)
    }

    /// Does again the step that was taken back.
    pub(crate) fn redo(&mut self) -> Option<Vec<Rect>> {
        let entry = self.redo.pop()?;
        let (inverse, bounds) = self.apply(entry);
        self.undo.push_back(inverse);
        Some(bounds)
    }
}

/// What a document holds, for tests: the ids the squares were made with, in z-order.
#[cfg(test)]
pub(crate) fn ids(document: &Document) -> Vec<u64> {
    document
        .elements
        .iter()
        .map(|element| tests::id_of(element))
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// A square that `id_of` reads the `id` back from.
    pub(super) fn square(id: u64) -> Element {
        let style = Style {
            size: 4.0,
            rgb: [0; 3],
            opacity: 1.0,
            roundness: 0.0,
            filled: false,
        };
        let x = f64::from(u32::try_from(id).unwrap_or(0)) * 20.0;
        let kind = Kind::Rectangle {
            min: Point::new(x, 0.0),
            max: Point::new(x + 10.0, 10.0),
        };
        Element::new(&kind, style).expect("an element")
    }

    pub(super) fn id_of(element: &Element) -> u64 {
        // the left edge is the square's x less half the stroke
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small test value"
        )]
        let id = ((element.bounds.x0 + 2.0) / 20.0).round() as u64;
        id
    }

    #[test]
    fn undo_puts_an_erased_element_back_at_its_place_in_the_z_order() {
        let mut document = Document::default();
        for id in 1..=4 {
            document.insert(square(id));
        }
        document.remove_where(|element| matches!(id_of(element), 2 | 3));
        assert_eq!(ids(&document), [1, 4]);
        document.undo();
        assert_eq!(ids(&document), [1, 2, 3, 4]);
        document.redo();
        assert_eq!(ids(&document), [1, 4]);
    }

    #[test]
    fn a_new_step_ends_the_redo_and_the_history_holds_256_steps() {
        let mut document = Document::default();
        for id in 0..300 {
            document.insert(square(id));
        }
        assert_eq!(document.undoable(), HISTORY_LIMIT);
        for _ in 0..HISTORY_LIMIT {
            assert!(document.undo().is_some());
        }
        assert!(document.undo().is_none());
        assert_eq!(document.len(), 300 - HISTORY_LIMIT);
        document.insert(square(1000));
        assert!(document.redo().is_none());
    }

    #[test]
    fn an_update_swaps_elements_and_undo_and_redo_swap_them_back() {
        let mut document = Document::default();
        for id in 1..=3 {
            document.insert(square(id));
        }
        let moved = Arc::new(
            document.elements()[1]
                .with_kind(&Kind::Rectangle {
                    min: Point::new(0.0, 100.0),
                    max: Point::new(10.0, 110.0),
                })
                .expect("an element"),
        );
        let id = moved.id;
        let before = document.get(id).map(|e| e.bounds);
        let bounds = document.update(vec![(1, moved)]);
        assert_eq!(bounds.len(), 2);
        assert_ne!(document.get(id).map(|e| e.bounds), before);
        assert_eq!(document.index_of(id), Some(1), "the id and the place stay");
        document.undo();
        assert_eq!(document.get(id).map(|e| e.bounds), before);
        document.redo();
        assert_ne!(document.get(id).map(|e| e.bounds), before);
    }

    #[test]
    fn a_clear_is_one_step() {
        let mut document = Document::default();
        for id in 1..=3 {
            document.insert(square(id));
        }
        assert_eq!(document.clear().len(), 3);
        assert!(document.is_empty());
        document.undo();
        assert_eq!(ids(&document), [1, 2, 3]);
    }

    #[derive(Debug, Clone)]
    enum Op {
        Insert,
        Erase(u8),
        Clear,
    }

    proptest! {
        #[test]
        fn undoing_every_step_empties_and_redoing_every_step_restores(
            ops in proptest::collection::vec(prop_oneof![
                Just(Op::Insert),
                (0_u8..8).prop_map(Op::Erase),
                Just(Op::Clear),
            ], 0..60)
        ) {
            let mut document = Document::default();
            let mut next = 0;
            let mut steps = 0;
            for op in ops {
                match op {
                    Op::Insert => {
                        next += 1;
                        document.insert(square(next));
                        steps += 1;
                    }
                    Op::Erase(modulus) => {
                        let removed = document.remove_where(|e| id_of(e).is_multiple_of(u64::from(modulus) + 2));
                        steps += usize::from(!removed.is_empty());
                    }
                    Op::Clear => {
                        let removed = document.clear();
                        steps += usize::from(!removed.is_empty());
                    }
                }
            }
            let end = ids(&document);
            for _ in 0..steps {
                prop_assert!(document.undo().is_some());
            }
            prop_assert!(document.undo().is_none());
            prop_assert!(document.is_empty());
            for _ in 0..steps {
                prop_assert!(document.redo().is_some());
            }
            prop_assert_eq!(ids(&document), end);
        }
    }
}
