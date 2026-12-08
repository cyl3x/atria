//! The `Sketch` global: annotations on canvases the config names.
//!
//! One document per canvas lives in the service, so every window on every output shows it. A
//! window asks `Sketch.tiles` for the part of a canvas that falls on its output; the pointer and
//! scroll events of the config's windows go to the edited canvas as actions.

mod document;
mod freehand;
mod geometry;
mod model;
mod options;
mod raster;
#[cfg(test)]
mod redraw;
mod select;
mod service;
mod stepping;
mod text;
mod tool;
mod view;

pub use model::{BrushKind, Property};
pub use options::{Options, ToolOptions};
pub use service::{Sketch, SketchConfig};
pub use tool::Tool;
pub use view::{
    Adjusted, Annotated, Cancel, Clear, DeleteSelection, Discard, KeyEvent, NothingToCancel,
    PointerEvent, Redo, ScrollEvent, SelectAll, SetActive, SetCanvas, SetColor, SetFilled,
    SetModifiers, SetTool, SketchBrush, SketchFills, SketchPoint, SketchRect, SketchSelection,
    SketchTile, SketchView, Tiles, ToggleEraser, Undo,
};
