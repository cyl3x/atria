//! What the `Tray` global shows: the view types its `.slint` file is generated from, the
//! projection from the published [`TrayState`] onto them, its actions, its activity, its event and
//! the function for a menu.

use std::borrow::Cow;

use atria_core::definition::{
    Action, Activity, Context, Event, FunctionOver, Length, Project, PropertyId, Query, Shape,
    Value, View,
};
use atria_core::{Cached, Image as ShownImage, ImageAnswer, ImageCache};

use crate::state::{Category, Icon, Item, ItemKey, MenuEntry, MenuEntryKind, Status};
use crate::state::{Toggle, ToggleState, TrayState};

/// An icon as the application gives it, of an item or of a menu entry.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "TrayIcon")]
pub struct TrayIconRow {
    /// A name from the icon theme, or a file's path; empty when the application sends only
    /// pixels.
    pub name: String,
    /// A picture: the one the application sent, or for an item one the service loaded from the
    /// file the name names; empty when there is none. A lookup that tries the name in the icon
    /// theme first shows the theme's icon for a name both have.
    pub pixels: ShownImage,
}

/// A tray item.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "TrayItem")]
pub struct TrayItemRow {
    /// What the actions name it by; stable while it's registered.
    pub id: String,
    /// The application's own id for it, such as `nm-applet`; may be empty.
    pub app_id: String,
    /// What the item is for.
    pub category: Category,
    /// How urgently the item wants to be seen.
    pub status: Status,
    /// Its name, such as `Network`; may be empty.
    pub title: String,
    /// Its tooltip's heading.
    pub tooltip_title: String,
    /// Its tooltip's text, which may hold simple HTML (`<b>`, `<br>`).
    pub tooltip_text: String,
    /// Its icon; meaningful while `has-icon`.
    #[shape(has_doc = "Whether `icon` is known: it is meaningful only while this is true.")]
    pub icon: Option<TrayIconRow>,
    /// The icon to show while it needs attention; meaningful while `has-attention-icon`.
    #[shape(
        has_doc = "Whether `attention-icon` is known: it is meaningful only while this is true."
    )]
    pub attention_icon: Option<TrayIconRow>,
    /// An icon to draw over the icon's corner, such as a badge; meaningful while
    /// `has-overlay-icon`.
    #[shape(
        has_doc = "Whether `overlay-icon` is known: it is meaningful only while this is true."
    )]
    pub overlay_icon: Option<TrayIconRow>,
    /// Whether it has a menu `Tray.menu` answers; without one, a right click is
    /// `Tray.context-menu`.
    pub menu_offered: bool,
    /// Whether it only offers its menu: `Tray.activate` opens the menu.
    pub menu_only: bool,
}

/// Which way a scroll goes: Slint's own `Orientation`, which the library doesn't declare again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    /// Up and down.
    Vertical,
    /// Left and right.
    Horizontal,
}

impl Shape for Orientation {
    fn slint_type() -> Cow<'static, str> {
        Cow::Borrowed("Orientation")
    }

    fn to_value(&self) -> Value {
        Value::variant("Orientation", self.as_str())
    }

    fn from_value(value: &Value) -> Option<Self> {
        let Value::Enum { name, variant } = value else {
            return None;
        };
        match (name.as_ref(), variant.as_ref()) {
            ("Orientation", "vertical") => Some(Self::Vertical),
            ("Orientation", "horizontal") => Some(Self::Horizontal),
            _ => None,
        }
    }
}

impl Orientation {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Vertical => "vertical",
            Self::Horizontal => "horizontal",
        }
    }
}

/// Whether a menu entry is a check box or a radio button.
#[derive(Debug, Clone, Copy, Default, PartialEq, Shape)]
#[shape(name = "TrayToggle")]
pub enum ToggleKind {
    /// Neither.
    #[default]
    None,
    /// A check box.
    Checkmark,
    /// A radio button.
    Radio,
}

/// An icon as the application gives it, of an item or of a menu entry.
// The library's `TrayIcon` again: its pixels are an answer's here, where the view's are a picture.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "TrayIcon")]
pub struct TrayMenuIconRow {
    /// A name from the icon theme, or a file's path; empty when the application sends only
    /// pixels.
    pub name: String,
    /// A picture: the one the application sent, or for an item one the service loaded from the
    /// file the name names; empty when there is none. A lookup that tries the name in the icon
    /// theme first shows the theme's icon for a name both have.
    pub pixels: ImageAnswer,
}

/// An entry of a menu. Submenus are in the same list, right after their entry: show the entries
/// whose `parent-id` is the submenu's, or indent by `depth`.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "TrayMenuEntry")]
pub struct TrayMenuEntryRow {
    /// What `Tray.menu-clicked` takes; 0 is the menu itself.
    pub id: i32,
    /// The entry whose submenu it's in; 0 at the top level, where the parent is the menu itself,
    /// which is never an entry: there is no `has-parent`.
    pub parent_id: i32,
    /// How deep it's nested: 0 at the top level.
    pub depth: u32,
    /// Whether the entry has a label or is a separator.
    pub kind: MenuEntryKind,
    /// Its text; empty for a separator.
    pub label: String,
    /// Whether it can be clicked; show a disabled one greyed out.
    pub enabled: bool,
    /// Whether the entry is a check box or a radio button.
    pub toggle: ToggleKind,
    /// The check box's or radio button's state; meaningful unless `toggle` is `none`.
    pub toggle_state: ToggleState,
    /// Its icon; meaningful while `has-icon`.
    #[shape(has_doc = "Whether `icon` is known: it is meaningful only while this is true.")]
    pub icon: Option<TrayMenuIconRow>,
    /// Whether it opens a submenu, whose entries may arrive only after `Tray.menu-about-to-show`.
    pub submenu_offered: bool,
}

/// The answer to `Tray.menu`: the entries of an item's menu.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
#[shape(name = "TrayMenu")]
pub struct TrayMenuRow {
    /// The entries, depth first; empty until the menu has been read.
    pub entries: Vec<TrayMenuEntryRow>,
}

/// What the `Tray` view shares on the UI thread: the pictures made from the pixels the items
/// came with, made once while the same pixels come, and gone with their item.
#[derive(Debug)]
pub struct TrayImages {
    pictures: ImageCache<Which>,
}

impl Default for TrayImages {
    fn default() -> Self {
        Self {
            pictures: ImageCache::new("tray (pixmaps)"),
        }
    }
}

impl Context for TrayImages {
    fn caches(&self, each: &mut dyn FnMut(&dyn Cached)) {
        each(&self.pictures);
    }
}

/// Which picture of an item an image is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Which {
    Icon(ItemKey),
    Attention(ItemKey),
    Overlay(ItemKey),
}

/// The system tray, from the tray service: the session's status notifier items (KDE's
/// specification, and libappindicator's items such as nm-applet's) and their menus. The session's
/// tray is hosted only while a `Logic` window places `TrayWatcher {}`, and the items are empty
/// without one.
///
/// Icons: an icon's `name` is a name from the icon theme, which `Icons.icon` finds (a file's
/// path is no name: `Icons.icon` gives nothing for it); `pixels` is a picture: the one the
/// application sent, or one the service loaded from the icon file the name names or from the
/// application's own icon directory, to show when the name is empty or not found. Menus are
/// read while a counting window reads the items or calls `Tray.menu`: each application is asked
/// to fill its menu in when the reading starts and told nothing when it stops.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Tray",
    availability,
    context = TrayImages,
    available_doc = "Whether the service runs; it doesn't while the session bus can't be reached with a `TrayWatcher` placed. The rest is empty while it doesn't."
)]
pub struct TrayView {
    /// The items, in the order they appeared, keyed by `id`.
    #[view(key = id, watched)]
    pub items: Vec<TrayItemRow>,
}

impl Project<TrayState> for TrayView {
    /// What the global shows of the tray. Pictures come from `images`, made once per icon while
    /// the pixels stay the same.
    fn project(state: &TrayState, images: &TrayImages) -> Self {
        Self {
            items: state
                .items
                .iter()
                .map(|item| item_row(item, images))
                .collect(),
        }
    }
}

/// Makes the shell the session's tray host while it exists: it owns
/// `org.kde.StatusNotifierWatcher` (or registers with the watcher that does) and follows the
/// items, also while every bar is hidden. Without one `Tray.items` is empty and no application's
/// item registers.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
#[activity(logic)]
pub struct TrayWatcher;

/// A primary click on an item, at the item's position in the calling window, as
/// `absolute-position` gives it.
/// The runtime knows neither where the compositor puts a normal window nor another window's
/// exclusive zone: a point from a normal window is off by that placement, a layer window's by the
/// zones that move it. A call from a `PopupWindow` is also off by the popup's place in its
/// window, since `absolute-position` stops at popups.
/// An item that only offers its menu (`menu-only`) isn't activated: see `tray-menu-requested`.
#[derive(Debug, Action)]
#[action(command, window_point)]
pub struct Activate {
    /// The item's `id`.
    pub item_id: String,
    /// The point's place in the window, horizontally.
    pub x: Length,
    /// The point's place in the window, vertically.
    pub y: Length,
}

/// A middle click on an item, at a point of the calling window.
#[derive(Debug, Action)]
#[action(command, window_point)]
pub struct SecondaryActivate {
    /// The item's `id`.
    pub item_id: String,
    /// The point's place in the window, horizontally.
    pub x: Length,
    /// The point's place in the window, vertically.
    pub y: Length,
}

/// Scrolling over an item, by steps, positive up or left, as `ClickArea.stepped` counts them.
#[derive(Debug, Action)]
#[action(command)]
pub struct Scroll {
    /// The item's `id`.
    pub item_id: String,
    /// How many steps.
    pub steps: i32,
    /// Which way.
    pub orientation: Orientation,
}

/// Asks an item without a menu to show its own context menu, at a point of the calling window.
#[derive(Debug, Action)]
#[action(command, window_point)]
pub struct ContextMenu {
    /// The item's `id`.
    pub item_id: String,
    /// The point's place in the window, horizontally.
    pub x: Length,
    /// The point's place in the window, vertically.
    pub y: Length,
}

/// Tells the application the submenu of entry `entry-id` is about to show, so it can fill it in.
#[derive(Debug, Action)]
#[action(command)]
pub struct MenuAboutToShow {
    /// The `id` of the item whose menu is open.
    pub item_id: String,
    /// The entry's `id`.
    pub entry_id: i32,
}

/// Clicks an entry of an open menu; menus are open while a window reads the items.
#[derive(Debug, Action)]
#[action(command)]
pub struct MenuClicked {
    /// The `id` of the item whose menu is open.
    pub item_id: String,
    /// The entry's `id`.
    pub entry_id: i32,
}

/// The menu of an item, its entries depth first. Every item's menu is kept current while a
/// window reads `Tray.items` or calls this, so a popup that opens on a right click has the
/// entries, and its size, in the frame it opens. `entries` is empty until the menu has been read,
/// and for an item that offers no menu (`menu-offered` says which).
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = TrayMenuRow)]
pub struct Menu {
    /// The item's `id`.
    pub item_id: String,
}

/// A primary click on an item that only offers its menu (`menu-only`), or that doesn't handle
/// a click (libappindicator's), and has a menu: show it, in a popup that calls `Tray.menu`
/// with the `item-id`. An item without a menu gets the context-menu call instead. It reaches the
/// window whose `Tray.activate` caused it, which on a per-output bar is the bar that was
/// clicked, not the one on the focused output.
#[derive(Debug, Clone, PartialEq, Event)]
#[event(reply)]
pub struct MenuRequested {
    /// The item's `id`.
    pub item_id: String,
}

impl FunctionOver<TrayState, TrayImages> for Menu {
    const READS: &'static [PropertyId] = &[TrayView::ITEMS];

    fn answer_over(&self, state: &TrayState, _images: &TrayImages) -> TrayMenuRow {
        state
            .menus
            .iter()
            .find(|(key, _)| key.0 == self.item_id)
            .map(|(_, entries)| menu_row(entries))
            .unwrap_or_default()
    }
}

fn item_row(item: &Item, images: &TrayImages) -> TrayItemRow {
    let icon = |which: fn(ItemKey) -> Which, icon: Option<&Icon>| {
        icon.map(|icon| icon_row(which(item.key.clone()), icon, images))
    };
    TrayItemRow {
        id: item.key.0.clone(),
        app_id: item.id.clone(),
        category: item.category,
        status: item.status,
        title: item.title.clone(),
        tooltip_title: item.tooltip.title.clone(),
        tooltip_text: item.tooltip.text.clone(),
        icon: icon(Which::Icon, item.icon.as_ref()),
        attention_icon: icon(Which::Attention, item.attention_icon.as_ref()),
        overlay_icon: icon(Which::Overlay, item.overlay_icon.as_ref()),
        menu_offered: item.has_menu,
        menu_only: item.item_is_menu,
    }
}

fn icon_row(which: Which, icon: &Icon, images: &TrayImages) -> TrayIconRow {
    TrayIconRow {
        name: icon.name.clone(),
        pixels: ShownImage(
            icon.pixels
                .as_ref()
                .map(|pixels| images.pictures.picture(which, pixels)),
        ),
    }
}

/// The answer to `Tray.menu` for a menu that has been read.
pub(crate) fn menu_row(entries: &[MenuEntry]) -> TrayMenuRow {
    TrayMenuRow {
        entries: entries.iter().map(entry_row).collect(),
    }
}

fn entry_row(entry: &MenuEntry) -> TrayMenuEntryRow {
    let (toggle, toggle_state) = match entry.toggle {
        Toggle::None => (ToggleKind::None, ToggleState::Off),
        Toggle::Checkmark(state) => (ToggleKind::Checkmark, state),
        Toggle::Radio(state) => (ToggleKind::Radio, state),
    };
    TrayMenuEntryRow {
        id: entry.id.0,
        parent_id: entry.parent.0,
        depth: entry.depth,
        kind: entry.kind,
        label: entry.label.clone(),
        enabled: entry.enabled,
        toggle,
        toggle_state,
        icon: entry.icon.as_ref().map(|icon| TrayMenuIconRow {
            name: icon.name.clone(),
            pixels: ImageAnswer(icon.pixels.clone()),
        }),
        submenu_offered: entry.has_submenu,
    }
}

#[cfg(test)]
mod tests {
    use atria_core::definition::{Service as _, Value, check_generated};
    use atria_test_support::Properties;
    use std::assert_matches;

    use super::*;
    use crate::Tray;
    use crate::state::{MenuEntryId, Pixels, Tooltip};

    fn pixels() -> Pixels {
        Pixels::new(1, 1, &[255, 0, 0, 255]).unwrap()
    }

    fn item_key() -> ItemKey {
        ItemKey(":1.42/org/ayatana/NotificationItem/app".into())
    }

    fn state() -> TrayState {
        let icon = Icon {
            name: "network-wireless".into(),
            pixels: Some(pixels()),
        };
        TrayState {
            items: vec![Item {
                key: item_key(),
                id: "nm-applet".into(),
                category: Category::Hardware,
                status: Status::NeedsAttention,
                title: "Network".into(),
                tooltip: Tooltip {
                    title: "Wi-Fi".into(),
                    text: "<b>home</b>".into(),
                },
                icon: Some(icon.clone()),
                attention_icon: None,
                overlay_icon: Some(icon),
                icon_theme_path: Some("/usr/share/app/icons".into()),
                has_menu: true,
                item_is_menu: false,
            }],
            menus: Vec::new(),
        }
    }

    #[test]
    fn an_item_shows_with_its_options_flattened() {
        let images = TrayImages::default();
        let view = TrayView::project(&state(), &images);
        let item = &view.items[0];
        assert_eq!(item.id, item_key().0);
        assert_eq!(item.app_id, "nm-applet");
        assert_eq!(item.tooltip_title, "Wi-Fi");
        assert_eq!(item.icon.as_ref().unwrap().name, "network-wireless");
        assert!(item.icon.as_ref().unwrap().pixels.0.is_some());
        assert!(item.attention_icon.is_none());
        assert!(item.overlay_icon.is_some());
        let value = item.to_value();
        assert_eq!(value.field("has-attention-icon"), Some(&Value::Bool(false)));
        assert_eq!(value.field("has-overlay-icon"), Some(&Value::Bool(true)));
        assert_eq!(
            value.field("status"),
            Some(&Value::variant("TrayStatus", "needs-attention"))
        );
        assert_eq!(
            value.field("icon-theme-path"),
            None,
            "the directory is the service's"
        );
    }

    #[test]
    fn a_menu_answers_its_entries_flat_and_the_default_has_none() {
        assert_eq!(TrayMenuRow::default().entries, []);
        let entry = MenuEntry {
            id: MenuEntryId(3),
            parent: MenuEntryId(0),
            depth: 0,
            kind: MenuEntryKind::Standard,
            label: "Enabled".into(),
            enabled: true,
            toggle: Toggle::Radio(ToggleState::Indeterminate),
            icon: Some(Icon {
                name: "folder".into(),
                pixels: Some(pixels()),
            }),
            has_submenu: false,
        };
        let menu = menu_row(&[entry]);
        let value = menu.to_value();
        let Some(Value::List(entries)) = value.field("entries") else {
            panic!("no entries: {value:?}");
        };
        let entry = &entries[0];
        assert_eq!(entry.field("id"), Some(&Value::Number(3.0)));
        assert_eq!(entry.field("depth"), Some(&Value::Number(0.0)));
        assert_eq!(
            entry.field("toggle"),
            Some(&Value::variant("TrayToggle", "radio"))
        );
        assert_eq!(
            entry.field("toggle-state"),
            Some(&Value::variant("TrayToggleState", "indeterminate"))
        );
        assert_eq!(entry.field("has-icon"), Some(&Value::Bool(true)));
        let Some(icon) = entry.field("icon") else {
            panic!("no icon: {entry:?}");
        };
        assert_matches!(icon.field("pixels"), Some(Value::Image(Some(_))));
    }

    fn global() -> atria_core::definition::GlobalDef {
        Tray::definition().globals.into_iter().next().unwrap()
    }

    #[test]
    fn the_clicks_take_a_point_of_the_window_and_the_other_actions_do_not() {
        let global = global();
        let mut points: Vec<_> = global
            .actions
            .iter()
            .filter(|action| action.window_point)
            .map(|action| action.name)
            .collect();
        points.sort_unstable();
        assert_eq!(points, ["activate", "context-menu", "secondary-activate"]);
    }

    #[test]
    fn the_view_shows_the_items_and_nothing_before_the_first_state() {
        let global = global();
        assert!(Properties::of(&global, None).get("items").is_some());
        let state = state();
        let shown = Properties::of(&global, Some(&state));
        let Some(Value::List(items)) = shown.get("items") else {
            panic!("no items: {shown:?}");
        };
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn pictures_are_made_once_and_dropped_with_their_item() {
        use atria_core::Cached as _;
        let images = TrayImages::default();
        let state = state();
        let first = TrayView::project(&state.clone(), &images);
        let second = TrayView::project(&state, &images);
        // the icon and the overlay
        assert_eq!(images.pictures.stats().entries, 2);
        assert_eq!(first, second);
        images.pictures.end_of_pass();
        images.pictures.end_of_pass();
        assert_eq!(images.pictures.stats().entries, 0);
    }

    #[test]
    fn an_items_icon_and_a_menu_entrys_declare_the_same_library_type() {
        use atria_core::definition::Declarations;
        let declared = |declare: fn(&mut Declarations)| {
            let mut declarations = Declarations::default();
            declare(&mut declarations);
            declarations.texts().to_vec()
        };
        assert_eq!(
            declared(TrayIconRow::declare),
            declared(TrayMenuIconRow::declare)
        );
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Tray::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }
}
