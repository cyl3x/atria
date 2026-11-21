//! What the `Icons` and `Images` globals declare: their views, which carry no property, and the
//! pictures they answer.

use atria_core::ImageAnswer;
use atria_core::definition::{Length, Project, Query, View};

use crate::IconsState;

/// Icons by name, as images. Names are looked up in the desktop's icon theme (GTK's, read once),
/// or in the theme a config names with `themed-icon`, falling back to `hicolor`. Files are
/// `Images`'s.
///
/// Icons are loaded off the UI thread while a counting window asks for them.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "Icons")]
pub struct IconsView {}

/// Pictures from files, scaled to the size a config asks for. A path is absolute, or starts with
/// `~/` for the home directory; a URL or a relative path gives no picture, which is why album art
/// goes through `Media`'s `art` and not a URL. PNG and JPEG are read, a JPEG turned upright by its
/// orientation tag, and read again when the file changes while a counting window asks for it.
///
/// The sizes are lengths: the picture has that many times the window's scale in pixels.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "Images")]
pub struct ImagesView {}

impl Project<IconsState> for IconsView {
    fn project(_state: &IconsState, (): &()) -> Self {
        Self {}
    }
}

impl Project<IconsState> for ImagesView {
    fn project(_state: &IconsState, (): &()) -> Self {
        Self {}
    }
}

/// An icon by name from the theme named `theme` (empty for GTK's), at `size` logical pixels,
/// decoded at the pixels of the window that shows it; empty while it loads, and when there's
/// none. A path or URL is no icon name: files are `Images`'s.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct ThemedIcon {
    /// An icon name.
    pub name: String,
    /// The icon theme.
    pub theme: String,
    /// The size in logical pixels.
    pub size: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are `size` times
    /// it.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// An icon from the desktop's icon theme by name (`firefox`, `audio-volume-high-symbolic`), at
/// `size` logical pixels, decoded at the pixels of the window that shows it; empty while it loads,
/// and when there's none. A path or URL is no icon name: files are `Images`'s.
/// `Icons.icon(name, 16px)`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct Icon {
    /// An icon name.
    pub name: String,
    /// The size in logical pixels.
    pub size: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are `size` times
    /// it.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// An application's icon from its id, such as a window's `app-id`, a notification's
/// `desktop-entry` or an application entry's `id` (`firefox.desktop`), at `size` logical
/// pixels, decoded at the pixels of the window that shows it: the `Icon` of its desktop entry (named after the id, also in lower
/// case, else the one whose `StartupWMClass` is the id; an entry in a subdirectory has the id of
/// its path with `/` turned into `-`), a theme name or a picture's path, else the id as an icon
/// name; empty while it loads, and when there's none. `Icons.app-icon(window.app-id, 16pt)`,
/// `Icons.app-icon(entry.id, 24px)`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct AppIcon {
    /// The application's id.
    pub app_id: String,
    /// The size in logical pixels.
    pub size: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are `size` times
    /// it.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// The icon a notification shows when it has no picture of its own: its `image-icon`, else its
/// `icon`, else the icon of its `desktop-entry` as `app-icon` finds it, taking the next while one
/// has none; empty while it loads, and when there's none. A picture the notification carries as
/// pixels is its `image`, which the config shows first:
/// `item.image.width > 0 ? item.image : Icons.notification-icon(item.image-icon, item.icon,
/// item.desktop-entry, 40pt)`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct NotificationIcon {
    /// The notification's `image-icon`.
    pub image_icon: String,
    /// The notification's `icon`.
    pub icon: String,
    /// The notification's `desktop-entry`.
    pub desktop_entry: String,
    /// The size in logical pixels.
    pub size: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are `size` times
    /// it.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// `app-icon` from the icon theme named `theme` (empty for GTK's): the icon of an application by
/// its id, looked up in that theme, falling back to `hicolor`. `Icons.themed-app-icon(window.app-id,
/// "Papirus", 16pt)`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct ThemedAppIcon {
    /// The application's id.
    pub app_id: String,
    /// The icon theme.
    pub theme: String,
    /// The size in logical pixels.
    pub size: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are `size` times
    /// it.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// `notification-icon` from the icon theme named `theme` (empty for GTK's): the notification's
/// `image-icon`, else its `icon`, else the icon of its `desktop-entry`, whichever the theme
/// has first, and a path the notification names as it is. `Icons.themed-notification-icon(
/// item.image-icon, item.icon, item.desktop-entry, "Papirus", 40pt)`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct ThemedNotificationIcon {
    /// The notification's `image-icon`.
    pub image_icon: String,
    /// The notification's `icon`.
    pub icon: String,
    /// The notification's `desktop-entry`.
    pub desktop_entry: String,
    /// The icon theme.
    pub theme: String,
    /// The size in logical pixels.
    pub size: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are `size` times
    /// it.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// The picture at `path` scaled to cover a box of `width` by `height`, its centre kept, for
/// wallpapers. Empty while it loads, and when there's none (no such file, not a PNG or JPEG, too
/// large to decode, a URL or relative path, or a size that is not between 1 and 16384).
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct Cover {
    /// An absolute path, or one starting `~/`.
    pub path: String,
    /// The box's width.
    pub width: Length,
    /// The box's height.
    pub height: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are the box
    /// times it.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// The picture at `path` scaled down to fit inside a box of `width` by `height`, its aspect kept;
/// a picture that fits already stays as it is. For avatars and album art. Empty while it loads,
/// and when there's none, as `cover`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct Contain {
    /// An absolute path, or one starting `~/`.
    pub path: String,
    /// The box's width.
    pub width: Length,
    /// The box's height.
    pub height: Length,
    /// The scale of the window that asks, which the runtime fills in: the pixels are the box
    /// times it.
    #[query(window_scale)]
    pub window_scale: f32,
}
