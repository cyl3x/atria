//! The `Shapes` global of the `@atria` library: functions that answer `Path` commands. The
//! [`Shapes`] service has nothing to run: the UI thread answers every function in the call.

mod path;
mod service;
mod view;

pub use service::Shapes;
pub use view::{Arc, ShapesState, ShapesView, Sparkline, SparklineArea};
