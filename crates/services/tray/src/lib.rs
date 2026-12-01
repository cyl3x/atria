//! The tray service: the session's `StatusNotifierItem`s (KDE's specification, with
//! libappindicator's quirks) and their menus over dbusmenu.
//!
//! [`Tray`] is an actor on atria-core's runtime and publishes one [`TrayState`] snapshot. While a
//! `Logic` window places [`TrayWatcher`] it hosts `org.kde.StatusNotifierWatcher` on the bus
//! address it's given, or registers as a host with another watcher that owns the name. It runs on
//! zbus on the services runtime. D-Bus types stay private: the state is plain data, icons are
//! names or RGBA pixels. Looking icon names up in a theme and drawing the tray aren't this
//! crate's. The crate also owns the `Tray` global of the `@atria` library: [`TrayView`] is what it
//! shows, and `ui/tray.slint` is generated from it.
//!
//! # Notes
//!
//! - **Watcher or host:** while a [`TrayWatcher`] is placed, the service requests
//!   `org.kde.StatusNotifierWatcher` with `ALLOW_REPLACEMENT`, queueing. While it owns the name it
//!   is the watcher at `/StatusNotifierWatcher`: `RegisterStatusNotifierItem`,
//!   `RegisterStatusNotifierHost`, `RegisteredStatusNotifierItems`,
//!   `IsStatusNotifierHostRegistered` (always true: the shell is a host), `ProtocolVersion` (0),
//!   and the `…Registered`/`…Unregistered` signals; it emits `StatusNotifierHostRegistered` when it
//!   takes the name. While another watcher owns it, the service registers with that one as a
//!   host, reads its `RegisteredStatusNotifierItems`, and follows its signals, which come through
//!   the mirror (the watcher's interface is a tracked object). `Owners` follows the watcher's name
//!   and tells which: the service's own connection, or a watcher to register with. Items stay
//!   across a change of watcher; they register with the new one themselves, and a registration of
//!   a known key is ignored. Either way the connection owns
//!   `org.kde.StatusNotifierHost-<pid>-<n>`: KDE's watcher refuses a host whose name isn't on the
//!   bus. The connection closes, and the items go, when the last element goes, so a placement
//!   later doesn't queue behind it. The watcher's registrations and the bus's news about its name
//!   are followed whether or not a window reads anything: their readers are applications.
//! - **Addresses:** a registration names a bus name (the item at `/StatusNotifierItem` on it), an
//!   object path on the caller's connection (libappindicator), or `name/path` as watchers list
//!   items. The item's key is name and path, the form KDE's watcher lists. An invalid one is
//!   refused with `InvalidArgs`; a name without owner isn't registered; the same object under its
//!   unique and a well-known name is registered once.
//! - **Following an item:** `Owners::follow_name` follows the item's name (a unique name registers
//!   as itself), and its owner is read from `Owners`; the item is `Mirror::track`ed at that owner
//!   and path, which subscribes to the owner's signals by its unique name (zbus can't tell senders
//!   apart by a well-known name) and reads every property with one `GetAll`. The item is registered
//!   once its owner is known and published once the mirror has read it; one whose `GetAll` failed
//!   is read again at its next `New…` signal. It leaves when its owner leaves or hands the name on,
//!   compared exactly: a prefix match would remove `:1.123` together with `:1.12`.
//! - **Properties, not proxies:** the item's properties come from the mirror (`Props`) and become
//!   an [`Item`]; an item whose properties didn't change in a picture keeps the earlier picture's
//!   pixels. Items announce changes with their own signals, not
//!   `PropertiesChanged` (one that does is applied by value), so zbus's property cache has nothing
//!   to follow; the crate calls methods directly.
//! - **Bounds:** an item is an app, so the mirror takes at most 9 MiB (a pixmap's limit and 1 MiB)
//!   of a reply or signal body (`Mirror::cap_bodies`) and keeps only scalars and string arrays; the
//!   rest of an oversized item's properties read as missing. The pixmaps are in a `GetAll` reply
//!   and stepped over.
//! - **Changes:** each `New*` signal marks its properties stale: `NewIcon` (and libappindicator's
//!   `NewIconThemePath`) the icon name, pixmap, and theme path; `NewAttentionIcon`,
//!   `NewOverlayIcon`, `NewTitle`, `NewToolTip`, theirs; `NewMenu`, which some items send, `Menu`
//!   and `ItemIsMenu`. The signals that come together name their properties once, and
//!   `Mirror::refresh_some` reads each with `Get`, absolute: a property the item answers an error
//!   for is missing and takes its default. Names asked for while a read of the item is in flight
//!   wait for it, so an item that announces changes without pause is read once per round trip.
//!   `NewStatus` carries the new status, which is taken from the signal and kept until the next
//!   one: an item that unexports its object right after announcing `Passive` stays passive.
//!   Other signals (`XAyatanaNewLabel`) cost nothing. The mirror follows all of an owner's
//!   signals, so a tray application's other signals wake the service too.
//! - **Nothing waits on an item:** every call to an item or a menu goes out on a call of its own
//!   with a 5 s timeout. An item that hangs keeps what was read last and holds up no other.
//! - **Lenient properties:** a property of the wrong type counts as missing, and a missing one
//!   takes its default (libappindicator has no `ItemIsMenu` or `ToolTip`). An unknown `Status` is
//!   active, an unknown `Category` application status. `Menu` at `/` or `/NO_DBUSMENU`
//!   (libappindicator without a menu) means none.
//! - **Icons:** the name and the pixmap are both kept; the UI looks the name up in the icon theme
//!   (it may be an absolute path) and falls back on the pixels. For an item that isn't in a
//!   sandbox the service itself looks the name up in `IconThemePath`
//!   (`<path>/hicolor/<size>/<context>/<name>.{png,svg}`, the service's size first, then
//!   `scalable`, then the closest, and then `<path>/<name>.{png,svg}`; listings are capped and no
//!   icon cache is read) and
//!   puts the file's pixels in the icon, as it does for a name that is a file. The pixels are the
//!   picture a config falls back on: a name-first lookup lets the user's theme override them. The
//!   directory itself isn't published. Of the pixmaps, the smallest whose shorter side is at least
//!   the size the service was created with, or the largest; it's converted from ARGB32 in network
//!   byte order to RGBA with the alpha premultiplied and shrunk to 256 px on its longer side when
//!   larger (bytes beyond the size are ignored, a pixmap with too few is skipped). A property of
//!   more than 8 MiB is refused as if the item had sent none. The replies are read whole and
//!   deserialized on the blocking pool, where zvariant hands each pixmap out as one slice. At most
//!   128 items are followed, 16 per connection. Pixels are an `Arc<[u8]>`, shared between
//!   snapshots, and between an item's reads while the picture doesn't change. Tooltip icons aren't
//!   kept. The runtime asks for 48 px (an icon of 24 logical pixels at scale 2) and makes an image
//!   from an icon's pixels once, keeping it while the same pixels come.
//! - **Actions:** `Activate` on an item with `ItemIsMenu`, or one that answers `Activate` with an
//!   error (libappindicator implements none), sends `ContextMenu` when the item has no dbusmenu,
//!   as Plasma does; one that has a dbusmenu sends the `tray-menu-requested(id)` event to the
//!   window that clicked, and the config shows the menu (`Tray.menu`). `SecondaryActivate`,
//!   `Scroll` (`vertical` or `horizontal`), and `ContextMenu` go through as they are. An action for
//!   an item that isn't published is dropped.
//! - **Menus** (`com.canonical.dbusmenu`) are followed while a counting window reads the items or
//!   calls `Tray.menu`: every item with a dbusmenu has its menu open, so the first right click
//!   finds it read and a popup has its real size. A menu's signals come from the items' owners,
//!   which the mirror follows already. The cost is one layout read per item, and one per update.
//!   Opening sends `AboutToShow(0)` (errors ignored: not every application implements it), and
//!   reads `GetLayout(0, -1, [])`; a node's children may be variants or structs. `LayoutUpdated`
//!   and `ItemsPropertiesUpdated` read the whole layout again, once at a time and once more if
//!   more came meanwhile, never patching it from the signal's values; `AboutToShow` for a submenu
//!   reads it again when the application answers that it changed. A layout reply over 8 MiB is refused unread, and a reply is deserialized and its
//!   icons decoded on the blocking pool. A click is `Event(id, "clicked", int32 0, 0)`. A menu
//!   whose first read fails is closed, and asked for again at the next change of an item; the
//!   item leaving ends it: the menu's signals are ignored from then on, and its attempt is `busy`
//!   again.
//! - **The menus in the answers** are each a flat list, depth first, each entry with its `parent`
//!   and `depth`: a Slint struct can't contain itself, and a list of structs is one model, which a
//!   cascading popup filters by parent and an inline menu indents by depth. Hidden entries are left
//!   out with their submenus; labels lose their mnemonic underscores (`__` is one underscore);
//!   `icon-data` PNGs are decoded to RGBA, premultiplied (up to 512 KiB encoded and 256 KiB
//!   decoded each, 8 MiB decoded for a menu, 300 entries); a PNG that doesn't decode loses its
//!   entry's icon only; a `toggle-state` other than 0 or 1 is indeterminate;
//!   `children-display` `submenu` or any child makes a submenu, whose entries may arrive only after
//!   `AboutToShow`.
//! - **Recovery:** every error is `Retry`: a bus that can't be reached or closes the connection,
//!   another watcher that doesn't take the host or list its items.

mod error;
mod item;
mod menu;
mod service;
mod state;
mod theme_path;
mod view;
mod watcher;

pub use error::Error;
pub use service::{Tray, TrayConfig};
pub use state::{
    Category, Icon, Item, ItemKey, MenuEntry, MenuEntryId, MenuEntryKind, Pixels, Status, Toggle,
    ToggleState, Tooltip, TrayState,
};
pub use view::{
    Activate, ContextMenu, Menu, MenuAboutToShow, MenuClicked, MenuRequested, Orientation, Scroll,
    SecondaryActivate, ToggleKind, TrayIconRow, TrayImages, TrayItemRow, TrayMenuEntryRow,
    TrayMenuIconRow, TrayMenuRow, TrayView, TrayWatcher,
};
