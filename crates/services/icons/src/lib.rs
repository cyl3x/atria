//! Icons and pictures, as the `Icons` and `Images` globals of the `@atria` library.
//!
//! [`Icons`] decodes them on the services runtime's blocking pool for the asks the counting
//! windows' bindings make, and answers with [`ImageAnswer`](atria_core::ImageAnswer)s, which the UI
//! thread shows as images once per decoded picture. It publishes nothing and keeps nothing: an
//! answer goes when its ask ends. `icon` never takes a path or URL: files are `Images`'s.
//!
//! # Notes
//!
//! - **The theme:** a name is looked up in the theme a config names (`themed-icon`), else in GTK's,
//!   read once by the first lookup that needs it ([`Theme`]). The directory name is passed to the
//!   lookup as it is, so a theme whose display name differs from its directory (breeze) is found.
//! - **Scale:** every icon and picture ask carries the scale of the window whose binding asks
//!   (`#[query(window_scale)]`), so the same name on outputs of two scales is two asks, each
//!   decoded at exactly its pixels.
//! - **Applications' icons:** `app-icon` and `notification-icon` read the desktop entries
//!   (`$XDG_DATA_HOME` and `$XDG_DATA_DIRS`, their `applications` directories, and the directories
//!   below them) on the blocking pool with the rest of a load. The answers are kept, and the
//!   `StartupWMClass` index is built by the first id that needs it; both are dropped when a
//!   directory's resolved path or modification time changes (a new or removed entry, or a profile
//!   switch), checked when a load starts. Nothing is read before the first ask.
//! - **Pictures** (`Images`) are decoded at the length asked for times the asking window's scale.
//!   Each decode waits for the one before it; the file is followed by its name in its directory
//!   while the picture is asked for, and decoded again after it changed.
//! - **No cache:** a decoded picture lives as the answer of its ask, so it is dropped with the
//!   ask, and no picture a window still shows is ever dropped for another.

mod app;
mod decode;
mod images;
mod inherit;
mod release;
mod service;
mod theme;
mod view;

pub use service::{Icons, IconsConfig, IconsState};
pub use theme::Theme;
pub use view::{
    AppIcon, Contain, Cover, Icon, IconsView, ImagesView, NotificationIcon, ThemedAppIcon,
    ThemedIcon, ThemedNotificationIcon,
};
