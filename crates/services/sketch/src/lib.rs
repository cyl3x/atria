//! The `Sketch` global: annotations drawn over the desktop or on a board.
//!
//! One document per canvas lives in the service, so every window on every output shows it. A
//! window asks `Sketch.tiles` for the part that falls on its output; the pointer and scroll
//! events of the config's windows go to the service as actions.

mod document;
mod freehand;
mod geometry;
mod model;
mod options;
mod raster;
mod select;
mod service;
mod stepping;
#[expect(dead_code, reason = "the text tool uses it")]
mod text;
mod tool;
mod view;

pub use model::{BrushKind, Canvas, Property};
pub use options::{Options, ToolOptions};
pub use service::{Sketch, SketchConfig};
pub use tool::Tool;
pub use view::{
    Adjusted, Cancel, Clear, DeleteSelection, NothingToCancel, PointerEvent, Redo, ScrollEvent,
    SelectAll, SetActive, SetCanvas, SetColor, SetFilled, SetModifiers, SetTool, SketchBrush,
    SketchFills, SketchPoint, SketchSelection, SketchTile, SketchView, Tiles, ToggleEraser, Undo,
};
