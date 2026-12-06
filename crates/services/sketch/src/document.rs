//! A document: the annotations in z-order and the history that undoes them.

use std::collections::VecDeque;
use std::sync::Arc;

use kurbo::{Point, Rect};

use crate::geometry::{self, FillRule, Kind, Style};

/// The entries a document keeps to undo.
pub(crate) const HISTORY_LIMIT: usize = 256;

/// One annotation, with what drawing and hit tests need computed once.
#[derive(Debug)]
pub(crate) struct Element {
    pub style: Style,
    pub bounds: Rect,
    pub rule: FillRule,
    pub contours: Vec<Vec<Point>>,
    pub path: Option<tiny_skia::Path>,
}

impl Element {
    /// `None` when nothing would be drawn.
    pub(crate) fn new(kind: &Kind, style: Style) -> Option<Self> {
        let outline = geometry::outline(kind, &style);
        let bounds = outline.bounds()?;
        let path = crate::raster::path_of(&outline);
        Some(Self {
            style,
            bounds,
            rule: outline.rule,
            contours: geometry::contours(&outline),
            path,
        })
    }
}

/// What a step of the history did, which undoes it.
#[derive(Debug, Clone)]
enum Entry {
    /// Elements went in at these indices, ascending.
    Insert(Vec<usize>),
    /// Elements came out of these indices, ascending.
    Remove(Vec<(usize, Arc<Element>)>),
}

#[derive(Debug, Default)]
pub(crate) struct Document {
    elements: Vec<Arc<Element>>,
    undo: VecDeque<Entry>,
    redo: Vec<Entry>,
    shared: Option<Arc<[Arc<Element>]>>,
}

impl Document {
    pub(crate) fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.elements.len()
    }

    #[cfg(test)]
    pub(crate) fn elements(&self) -> &[Arc<Element>] {
        &self.elements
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
    pub(crate) fn insert(&mut self, element: Element) -> Rect {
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
