//! The published state: the tray's items in registration order, and the menus that are followed.

use std::fmt;
use std::path::PathBuf;

pub use atria_core::Pixels;
use atria_core::definition::Shape;

/// An item's key: the address it's registered at, its bus name followed by its object path
/// (`:1.42/org/ayatana/NotificationItem/app`,
/// `org.kde.StatusNotifierItem-1234-1/StatusNotifierItem`), the form
/// `RegisteredStatusNotifierItems` lists.
///
/// The same for as long as the item is registered: the key to keep rows by and to address
/// actions to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemKey(pub String);

impl fmt::Display for ItemKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The tray service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayState {
    /// The items, in the order they registered. An item appears once its properties have been
    /// read, and leaves when its application unregisters it or leaves the bus.
    pub items: Vec<Item>,
    /// The menus that have been read, by their item's key: every item's while a window reads the
    /// items. An item whose menu is not read yet, or has none, is not listed.
    pub menus: Vec<(ItemKey, Vec<MenuEntry>)>,
}

/// A tray item (`org.kde.StatusNotifierItem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Its key: what actions name it by.
    pub key: ItemKey,
    /// The application's id for it (`Id`), such as `nm-applet`; may be empty.
    pub id: String,
    /// What kind of item it is.
    pub category: Category,
    /// Whether and how urgently it wants to be seen.
    pub status: Status,
    /// Its name for people, such as `Network`; may be empty.
    pub title: String,
    /// Its tooltip; both texts may be empty.
    pub tooltip: Tooltip,
    /// Its icon. `None` when the item gives neither a name nor pixels.
    pub icon: Option<Icon>,
    /// The icon to show instead while the status is [`Status::NeedsAttention`], if it gives one.
    pub attention_icon: Option<Icon>,
    /// An icon to draw over the icon's corner, such as a badge, if it gives one.
    pub overlay_icon: Option<Icon>,
    /// A directory to look the item's icon names up in before the icon theme (`IconThemePath`),
    /// laid out like an icon theme or holding the image files directly.
    pub icon_theme_path: Option<PathBuf>,
    /// Whether it has a dbusmenu, which a placed `Tray.menu` call opens. Without one, a right
    /// click is the `Tray.context-menu` action.
    pub has_menu: bool,
    /// Whether the item only offers its menu (`ItemIsMenu`): `Tray.activate` emits
    /// [`MenuRequested`](crate::MenuRequested), or sends `ContextMenu` without a dbusmenu, instead
    /// of activating it.
    pub item_is_menu: bool,
}

/// What kind of item it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "TrayCategory")]
pub enum Category {
    /// An application's own status, such as a mail client's. Also any category the item names
    /// that the specification doesn't.
    #[default]
    ApplicationStatus,
    /// A messenger's.
    Communications,
    /// A system service's, such as an update notifier's.
    SystemServices,
    /// A device's, such as a battery or a network.
    Hardware,
}

/// Whether and how urgently an item wants to be seen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "TrayStatus")]
pub enum Status {
    /// Nothing to report: a tray may hide it.
    Passive,
    /// The usual state. Also any status the item names that the specification doesn't.
    #[default]
    Active,
    /// Wants the user's attention: show its attention icon, if it has one.
    NeedsAttention,
}

/// An item's tooltip (`ToolTip`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tooltip {
    /// Its heading.
    pub title: String,
    /// Its body, which may hold the HTML subset the specification allows (`<b>`, `<i>`, `<br>`, …).
    pub text: String,
}

/// An icon as the application gives it, not looked up yet: a name, pixels, or both. A config
/// that looks the name up in its icon theme first lets the theme override a picture the service
/// loaded for the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    /// A name in the freedesktop icon theme, or an absolute path or `file://` URL of an image
    /// file, which the library's `Icons.icon` doesn't load. Empty when the application gives
    /// only pixels.
    pub name: String,
    /// The picture the application sent, or the service loaded from the file `name` names or,
    /// for an item that isn't in a sandbox, from the item's `IconThemePath`. For an item's icons,
    /// the size closest to the size the service was created with.
    pub pixels: Option<Pixels>,
}

/// A menu entry's id in its menu, what actions name it by. The menu itself is 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MenuEntryId(pub i32);

impl fmt::Display for MenuEntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An entry of a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    /// Its id, the same while the menu is open, unless the application rebuilds it.
    pub id: MenuEntryId,
    /// The entry whose submenu it's in; `MenuEntryId(0)` at the top level.
    pub parent: MenuEntryId,
    /// How deep it's nested: 0 at the top level, 1 in a submenu of it, and so on.
    pub depth: u32,
    /// An entry or a separator.
    pub kind: MenuEntryKind,
    /// Its text, with the mnemonics' underscores removed. Empty for a separator.
    pub label: String,
    /// Whether it can be clicked; a disabled entry is shown greyed out.
    pub enabled: bool,
    /// Whether it's a check box or a radio button, and its state.
    pub toggle: Toggle,
    /// Its icon, if it has one: a name, or pixels the application sent.
    pub icon: Option<Icon>,
    /// Whether it opens a submenu. The submenu's entries may only arrive after
    /// `Tray.menu-about-to-show`.
    pub has_submenu: bool,
}

/// What a menu entry is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "TrayMenuEntryKind")]
pub enum MenuEntryKind {
    /// An entry with a label.
    #[default]
    Standard,
    /// A line between groups of entries.
    Separator,
}

/// Whether a menu entry is a check box or a radio button.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Toggle {
    /// Neither.
    #[default]
    None,
    /// A check box in this state.
    Checkmark(ToggleState),
    /// A radio button in this state.
    Radio(ToggleState),
}

/// A check box's or a radio button's state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
#[shape(name = "TrayToggleState")]
pub enum ToggleState {
    /// Not checked.
    Off,
    /// Checked.
    On,
    /// Neither, such as for a selection where only some are on. Also what the application
    /// sends no state for.
    #[default]
    Indeterminate,
}
