//! The `Icons` and `Images` globals of the `@atria` library: icons from the icon theme by name
//! (`icon` never takes a path or URL: files are `Images`'s), application icons by id, the
//! files a notification names, and pictures from files a config names. [`Icons`] decodes them on
//! the services runtime's blocking pool for the asks the counting windows' bindings make, and
//! answers with [`ImageAnswer`](atria_core::ImageAnswer)s, which the UI thread shows as images
//! once per decoded picture. The service publishes nothing and keeps nothing: an answer goes when
//! its ask ends.
//!
//! # Notes
//!
//! - **The theme:** a name is looked up in the theme a config names (`themed-icon`), else in GTK's,
//!   read once by the first lookup that needs it: `gsettings`, else `gtk-icon-theme-name` in
//!   `gtk-3.0/settings.ini`, else `hicolor`. The directory name is passed to the lookup as it is,
//!   so a theme whose display name differs from its directory (breeze) is found.
//! - **Scale:** every icon and picture ask carries the scale of the window whose binding asks
//!   (`#[query(window_scale)]`), so the same name on outputs of two scales is two asks, each
//!   decoded at exactly its pixels.
//! - **Applications' icons:** `app-icon` and `notification-icon` find an application's icon by its
//!   id through the desktop entries (`$XDG_DATA_HOME` and `$XDG_DATA_DIRS`, their `applications`
//!   directories, and the directories below them, whose entries have the id of their path with `/`
//!   turned into `-`) on the blocking pool with the rest of a load: the entry named after the id
//!   (also lower-cased), else the one whose `StartupWMClass` equals it in any case, else the id as
//!   an icon name. The answers are kept, and the `StartupWMClass` index is built by the first id
//!   that needs it; both are dropped when a directory's resolved path or modification time changes
//!   (a new or removed entry, or a profile switch), checked when a load starts. Nothing is read
//!   before the first ask.
//! - **Pictures** (`Images`) are decoded at the length asked for times the asking window's scale,
//!   scaled to cover a box or fit inside one, a JPEG turned upright by its orientation tag. A path
//!   is absolute or `~/`; a URL or relative path gives none. Each decode waits for the one before
//!   it; the file is followed by its name in its directory while the picture is asked for, and
//!   decoded again after it changed.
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
