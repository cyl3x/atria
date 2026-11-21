//! The pointer's cursor over a window: Slint's `mouse-cursor` as a `wp_cursor_shape_v1` shape.

use i_slint_core::{cursor::MouseCursorInner, items::BuiltInMouseCursor as MouseCursor};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;

/// What the pointer shows over a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cursor {
    Shape(Shape),
    Hidden,
}

impl Default for Cursor {
    fn default() -> Self {
        Self::Shape(Shape::Default)
    }
}

impl Cursor {
    /// The cursor for Slint's; an image cursor, which shapes can't show, is the default arrow.
    pub(crate) fn of(cursor: &MouseCursorInner) -> Self {
        let MouseCursorInner::BuiltIn(cursor) = cursor else {
            return Self::default();
        };
        Self::Shape(match cursor {
            MouseCursor::None => return Self::Hidden,
            MouseCursor::Help => Shape::Help,
            MouseCursor::Pointer => Shape::Pointer,
            MouseCursor::Progress => Shape::Progress,
            MouseCursor::Wait => Shape::Wait,
            MouseCursor::Crosshair => Shape::Crosshair,
            MouseCursor::Text => Shape::Text,
            MouseCursor::Alias => Shape::Alias,
            MouseCursor::Copy => Shape::Copy,
            MouseCursor::Move => Shape::Move,
            MouseCursor::NoDrop => Shape::NoDrop,
            MouseCursor::NotAllowed => Shape::NotAllowed,
            MouseCursor::Grab => Shape::Grab,
            MouseCursor::Grabbing => Shape::Grabbing,
            MouseCursor::ColResize => Shape::ColResize,
            MouseCursor::RowResize => Shape::RowResize,
            MouseCursor::NResize => Shape::NResize,
            MouseCursor::EResize => Shape::EResize,
            MouseCursor::SResize => Shape::SResize,
            MouseCursor::WResize => Shape::WResize,
            MouseCursor::NeResize => Shape::NeResize,
            MouseCursor::NwResize => Shape::NwResize,
            MouseCursor::SeResize => Shape::SeResize,
            MouseCursor::SwResize => Shape::SwResize,
            MouseCursor::EwResize => Shape::EwResize,
            MouseCursor::NsResize => Shape::NsResize,
            MouseCursor::NeswResize => Shape::NeswResize,
            MouseCursor::NwseResize => Shape::NwseResize,
            _ => Shape::Default,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slint_cursors_become_shapes() {
        let of = |cursor| Cursor::of(&MouseCursorInner::BuiltIn(cursor));
        assert_eq!(of(MouseCursor::Default), Cursor::Shape(Shape::Default));
        assert_eq!(of(MouseCursor::Pointer), Cursor::Shape(Shape::Pointer));
        assert_eq!(of(MouseCursor::Text), Cursor::Shape(Shape::Text));
        assert_eq!(
            of(MouseCursor::NwseResize),
            Cursor::Shape(Shape::NwseResize)
        );
        assert_eq!(of(MouseCursor::None), Cursor::Hidden);
    }
}
