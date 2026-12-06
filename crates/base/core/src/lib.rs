//! The foundation every service crate shares, without a UI library.
//!
//! It owns:
//! - the [`actor`] runtime services run on;
//! - the [`definition`] of what a service shows a config: its globals and the generated Slint text;
//! - what a check finds in a config: [`Diagnostic`];
//! - what a failure means: [`Recovery`], [`UnavailableReason`], [`Availability`];
//! - the drivers periodic and external work shares: [`Aligned`], [`FileWatch`], [`Process`],
//!   [`spawn_blocking`];
//! - what each service costs ([`service_metrics`]);
//! - helpers for text, images and secrets that come from outside;
//! - the [`ui`] capability a service reaches the UI thread's platform through.
//!
//! It doesn't own helpers for particular backends.

pub mod actor;
mod align;
pub mod definition;
mod diagnostic;
mod error;
mod file;
mod file_watch;
pub mod fuzzy;
mod image;
mod memory;
mod metrics;
mod process;
/// What the runtime and the test kit use of the actor and the definition.
///
/// The mailbox and the services thread, the table of attempts, the tables that map elements and
/// events to services. A service crate doesn't name them.
pub mod runtime {
    pub use crate::actor::events::{BoxedEvent, Events};
    pub use crate::actor::handlers::{Async, BoxedAction, Plain};
    pub use crate::actor::lifecycle::{Lifecycle, Phase, Step};
    pub use crate::actor::mailbox::Mailbox;
    pub use crate::actor::services::{Services, ServicesThread};
    pub use crate::actor::supervise::{Local, ServiceHandle, Spawned};
    pub use crate::definition::attempts::{Attempts, Began, Call, Ended, GRACE, UNSEEN_CAP};
    pub use crate::definition::tables::{Duplicate, Element, Tables};
}
pub mod runtime_dir;
mod secret;
mod text;
pub mod ui;
mod wall_sleep;

pub use align::{Aligned, sleep_until_next, until_next, wait_for_due};
pub use diagnostic::{Diagnostic, Label, Place, Severity, Span};
pub use error::{Availability, Error, Recover, Recovery, UnavailableReason, error_chain};
pub use file::write_file_atomically;
pub use file_watch::{
    Detail, EntryChange, FileEvent, FileWatch, FileWatchError, WatchId, wait_for_socket,
};
pub use image::{
    CacheStats, Cached, Image, ImageAnswer, ImageCache, LARGE_PICTURE, Picture, Pixels,
};
pub use memory::{lock_pages, protect_memory};
pub use metrics::{
    EventCounter, OTHER, PartMetrics, ServiceMetrics, WorkState, counted, ended_blocking_cpu,
    event_counter, service_metrics, spawn_blocking, spawn_blocking_as,
};
pub use process::{
    Counted, Followed, HelperKind, HelperMetrics, MAX_LINE, MAX_OUTPUT, MAX_STDERR, Output,
    Process, ProcessError, Run, STOP_PATIENCE, helper_metrics, spawn_child,
};
pub use secret::Secret;
pub use text::{
    MAX_ACTIONS, MAX_LIST_ITEMS, MAX_MENU_ENTRIES, MAX_NAME_CHARS, MAX_TEXT_CHARS, bounded,
    bounded_line, bounded_line_lossy,
};
