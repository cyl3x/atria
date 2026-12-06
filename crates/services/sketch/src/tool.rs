//! The tools and what they can adjust.

use atria_core::definition::Shape;

/// What the pointer does on the canvas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Shape)]
#[shape(name = "SketchTool")]
pub enum Tool {
    /// A freehand line.
    #[default]
    Pen,
    /// A straight line.
    Line,
    /// A line with a head at its end.
    Arrow,
    /// An equilateral triangle.
    Triangle,
    /// A rectangle.
    Rectangle,
    /// An ellipse.
    Ellipse,
    /// A text.
    Text,
    /// Removes whole annotations.
    Eraser,
    /// Selects annotations.
    Select,
}

impl Tool {
    /// Every tool, in the order of the options' array.
    pub const ALL: [Self; 9] = [
        Self::Pen,
        Self::Line,
        Self::Arrow,
        Self::Triangle,
        Self::Rectangle,
        Self::Ellipse,
        Self::Text,
        Self::Eraser,
        Self::Select,
    ];

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|tool| *tool == self).unwrap_or(0)
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "pen" => Self::Pen,
            "line" => Self::Line,
            "arrow" => Self::Arrow,
            "triangle" => Self::Triangle,
            "rectangle" => Self::Rectangle,
            "ellipse" => Self::Ellipse,
            "text" => Self::Text,
            "eraser" => Self::Eraser,
            "select" => Self::Select,
            _ => return None,
        })
    }

    /// Whether the tool has a size and an opacity.
    pub(crate) fn sized(self) -> bool {
        self != Self::Select
    }

    /// Whether the tool's opacity can change.
    pub(crate) fn has_opacity(self) -> bool {
        !matches!(self, Self::Select | Self::Eraser)
    }

    pub(crate) fn has_roundness(self) -> bool {
        matches!(
            self,
            Self::Pen | Self::Line | Self::Arrow | Self::Triangle | Self::Rectangle | Self::Text
        )
    }

    /// Whether the tool draws a shape that can be filled.
    pub(crate) fn fills(self) -> bool {
        matches!(self, Self::Triangle | Self::Rectangle | Self::Ellipse)
    }

    /// Whether the tool creates a shape by a drag from a corner.
    pub(crate) fn is_shape(self) -> bool {
        matches!(
            self,
            Self::Line | Self::Arrow | Self::Triangle | Self::Rectangle | Self::Ellipse
        )
    }
}

/// One value per tool.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolMap<T>([T; 9]);

impl<T> ToolMap<T> {
    pub(crate) fn from_fn(make: impl FnMut(Tool) -> T) -> Self {
        Self(Tool::ALL.map(make))
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "Tool::index is below 9, which a test proves"
    )]
    pub(crate) fn get(&self, tool: Tool) -> &T {
        &self.0[tool.index()]
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "Tool::index is below 9, which a test proves"
    )]
    pub(crate) fn get_mut(&mut self, tool: Tool) -> &mut T {
        &mut self.0[tool.index()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_its_own_slot() {
        let mut map = ToolMap::from_fn(|tool| tool);
        for tool in Tool::ALL {
            assert_eq!(*map.get(tool), tool);
            *map.get_mut(tool) = Tool::Select;
        }
        assert!(Tool::ALL.iter().all(|tool| *map.get(*tool) == Tool::Select));
    }
}
