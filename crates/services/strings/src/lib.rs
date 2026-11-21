//! The `Strings` global of the `@atria` library: text and number functions that bindings call,
//! which Slint's expressions lack. The [`Strings`] service has nothing to run: the UI thread
//! answers every function at once, from a cache of compiled patterns.

mod service;
mod text;
mod view;

pub use service::Strings;
pub use text::{Matching, Patterns};
pub use view::{
    Bytes, Capture, Duration, Filter, FirstMatch, Join, Lower, Matches, Number, Replace, Split,
    StringsState, StringsView, Trim, Upper,
};
