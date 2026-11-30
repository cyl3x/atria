//! A `StatusNotifierItem` on the bus: where it lives, reading the properties the mirror holds into
//! plain data, which properties each of its signals makes stale, and calling its methods. Pure
//! apart from the calls, so it's tested without a bus.

use std::path::PathBuf;

use atria_core::{MAX_NAME_CHARS, MAX_TEXT_CHARS, bounded, bounded_line};
use atria_dbus::{Lenient, Mirror, Props};
use serde::Deserialize;
use tracing::debug;
use zbus::names::{OwnedBusName, OwnedUniqueName};
use zbus::{Connection, Message, OwnedObjectPath, Type};

use crate::state::{Category, Icon, Item, ItemKey, Pixels, Status, Tooltip};

pub(crate) const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// The properties the mirror keeps of an item: every one the tray reads except the pixmaps and the
/// tooltip, which hold byte arrays that cost about 64 bytes per byte there. They are read typed
/// ([`fetch_typed`]).
pub(crate) const MIRRORED: &[&str] = &[
    "Id",
    "Category",
    "Title",
    "Status",
    "IconName",
    "AttentionIconName",
    "OverlayIconName",
    "IconThemePath",
    "ItemIsMenu",
    "Menu",
];

/// The most bytes of a reply or signal body the mirror takes from an item. A `GetAll` carries the
/// pixmaps too, which the mirror steps over at no cost in memory, so the limit is a pixmap's and
/// 1 MiB for the strings.
pub(crate) const MAX_MIRRORED_BYTES: usize = MAX_PIXMAP_BYTES + (1 << 20);
/// The most bytes of a pixmap property that are read: a 1024 by 1024 icon is 4 MiB, and a larger
/// reply is refused as if the item had sent none.
pub(crate) const MAX_PIXMAP_BYTES: usize = 8 << 20;
/// The longest side a pixmap is kept at; larger ones are shrunk. Icons show at a few dozen points.
const MAX_PIXMAP_SIDE: u32 = 256;

/// The properties read outside the mirror: the pixmaps and the tooltip, whose icon is one too.
pub(crate) const TYPED: [&str; 4] = [
    "IconPixmap",
    "AttentionIconPixmap",
    "OverlayIconPixmap",
    "ToolTip",
];
/// Where an item registered by its bus name alone lives.
const DEFAULT_PATH: &str = "/StatusNotifierItem";

/// Where an item lives: a bus name, unique or well-known, and an object path. Both are valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Address {
    pub(crate) name: OwnedBusName,
    pub(crate) path: OwnedObjectPath,
}

impl Address {
    /// Reads `service` as `RegisterStatusNotifierItem` receives it from `sender`, or as a watcher
    /// lists an item (without a sender):
    ///
    /// - an object path alone, how libappindicator registers: that path on `sender`;
    /// - a bus name followed by an object path, how watchers list items: `name/path`;
    /// - a bus name alone, as the specification says: `/StatusNotifierItem` on that name.
    ///
    /// `None` for an invalid bus name or object path, or an object path without a sender.
    pub(crate) fn parse(service: &str, sender: Option<&str>) -> Option<Self> {
        let (name, path) = if service.starts_with('/') {
            (sender?, service.to_owned())
        } else if let Some((name, path)) = service.split_once('/') {
            (name, format!("/{path}"))
        } else {
            (service, DEFAULT_PATH.to_owned())
        };
        Some(Self {
            name: OwnedBusName::try_from(name).ok()?,
            path: OwnedObjectPath::try_from(path).ok()?,
        })
    }

    /// The key the item is published and listed under: its name followed by its path.
    pub(crate) fn key(&self) -> ItemKey {
        ItemKey(format!("{}{}", self.name.as_str(), self.path.as_str()))
    }
}

/// A pixmap as items send them, `(iiay)`: ARGB32 in network byte order. The bytes are borrowed
/// from the message, which zvariant hands out as one slice; read element by element they would
/// cost the thread tens of milliseconds a megabyte.
#[derive(Debug, Deserialize, Type)]
pub(crate) struct Pixmap<'a> {
    pub(crate) width: i32,
    pub(crate) height: i32,
    #[serde(borrow)]
    pub(crate) argb: &'a [u8],
}

/// A tooltip as the state shows it: items choose its texts, so they are bounded and cleaned.
fn shown(tooltip: RawTooltip<'_>) -> Tooltip {
    Tooltip {
        title: bounded_line(tooltip.title, MAX_NAME_CHARS),
        text: bounded(tooltip.text, MAX_TEXT_CHARS),
    }
}

/// A tooltip as items send it, `(sa(iiay)ss)`. Its icon isn't shown.
#[derive(Debug, Deserialize, Type)]
struct RawTooltip<'a> {
    _icon_name: String,
    #[serde(borrow)]
    _icon_pixmap: Vec<Pixmap<'a>>,
    title: String,
    text: String,
}

/// The properties a signal makes stale, as a set: a targeted read fetches only those.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Groups(u8);

impl Groups {
    const TITLE: Self = Self(1);
    const ICON: Self = Self(1 << 1);
    const ATTENTION_ICON: Self = Self(1 << 2);
    const OVERLAY_ICON: Self = Self(1 << 3);
    const TOOLTIP: Self = Self(1 << 4);
    const STATUS: Self = Self(1 << 5);
    const MENU: Self = Self(1 << 6);

    const PROPERTIES: [(Self, &'static [&'static str]); 7] = [
        (Self::TITLE, &["Title"]),
        (Self::ICON, &["IconName", "IconPixmap", "IconThemePath"]),
        (
            Self::ATTENTION_ICON,
            &["AttentionIconName", "AttentionIconPixmap"],
        ),
        (
            Self::OVERLAY_ICON,
            &["OverlayIconName", "OverlayIconPixmap"],
        ),
        (Self::TOOLTIP, &["ToolTip"]),
        (Self::STATUS, &["Status"]),
        (Self::MENU, &["Menu", "ItemIsMenu"]),
    ];

    /// The properties the signal `member` of the item interface announces as changed. `None` for
    /// a signal that announces nothing shown, such as libappindicator's `XAyatanaNewLabel`.
    ///
    /// `NewIconThemePath` (libappindicator) and `NewMenu` aren't in the specification, but some
    /// items send them.
    pub(crate) fn for_signal(member: &str) -> Option<Self> {
        match member {
            "NewTitle" => Some(Self::TITLE),
            "NewIcon" | "NewIconThemePath" => Some(Self::ICON),
            "NewAttentionIcon" => Some(Self::ATTENTION_ICON),
            "NewOverlayIcon" => Some(Self::OVERLAY_ICON),
            "NewToolTip" => Some(Self::TOOLTIP),
            "NewStatus" => Some(Self::STATUS),
            "NewMenu" => Some(Self::MENU),
            _ => None,
        }
    }

    pub(crate) fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether the set has an icon, whose name may name a file.
    pub(crate) fn has_icon(self) -> bool {
        self.0 & (Self::ICON.0 | Self::ATTENTION_ICON.0 | Self::OVERLAY_ICON.0) != 0
    }

    fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// The names of the properties in the set that the mirror keeps.
    pub(crate) fn names(self) -> Vec<&'static str> {
        self.all_names()
            .filter(|name| !TYPED.contains(name))
            .collect()
    }

    /// The names of the pixmap properties in the set.
    pub(crate) fn typed_names(self) -> Vec<&'static str> {
        self.all_names()
            .filter(|name| TYPED.contains(name))
            .collect()
    }

    fn all_names(self) -> impl Iterator<Item = &'static str> {
        Self::PROPERTIES
            .into_iter()
            .filter(move |(group, _)| self.contains(*group))
            .flat_map(|(_, names)| names.iter().copied())
    }
}

/// What an item sends that the mirror doesn't hold: its pixmaps, decoded and chosen for the icon
/// size, and its tooltip's texts.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Typed {
    pub(crate) icon: Option<Pixels>,
    pub(crate) attention: Option<Pixels>,
    pub(crate) overlay: Option<Pixels>,
    /// The pictures the icons' names say, as files: each name with the pixels it loaded, `None`
    /// until it has, and for good when the item is sandboxed or the file doesn't load.
    pub(crate) files: Vec<(String, Option<Pixels>)>,
    pub(crate) tooltip: Tooltip,
    /// The status the last `NewStatus` carried, which an item that drops its object right after
    /// announcing `Passive` can't be asked for.
    pub(crate) status: Option<Status>,
}

impl Typed {
    /// The pixels loaded from the file `name` names, if they have.
    fn file(&self, name: &str) -> Option<&Pixels> {
        self.files
            .iter()
            .find(|(file, _)| file == name)
            .and_then(|(_, pixels)| pixels.as_ref())
    }

    /// Takes what a typed read found; a value that is the same as before stays as it was.
    pub(crate) fn set(&mut self, read: Read) {
        match read {
            Read::Pixmap(name, pixels) => {
                let slot = match name {
                    "IconPixmap" => &mut self.icon,
                    "AttentionIconPixmap" => &mut self.attention,
                    "OverlayIconPixmap" => &mut self.overlay,
                    _ => return,
                };
                if *slot != pixels {
                    *slot = pixels;
                }
            }
            Read::Tooltip(tooltip) => {
                if self.tooltip != tooltip {
                    self.tooltip = tooltip;
                }
            }
        }
    }
}

/// One property read typed.
#[derive(Debug)]
pub(crate) enum Read {
    Pixmap(&'static str, Option<Pixels>),
    Tooltip(Tooltip),
}

/// An item the service follows: where it is, and what the mirror knows of it.
#[derive(Debug)]
pub(crate) struct Tracked {
    pub(crate) address: Address,
    pub(crate) key: ItemKey,
    /// The unique name that owns the item's bus name.
    pub(crate) owner: OwnedUniqueName,
    /// The published form; `None` until the item's first read is in.
    pub(crate) item: Option<Item>,
    /// Its dbusmenu's object path.
    pub(crate) menu: Option<OwnedObjectPath>,
    pub(crate) typed: Typed,
    /// Whether the pixmaps were read once, which an item waits for before it shows.
    pub(crate) typed_read: bool,
    /// Whether a typed read of some of them is in flight.
    pub(crate) typing: bool,
    /// The names asked for while one is, to read together once it's done.
    pub(crate) typing_queued: Vec<&'static str>,
    /// Whether the item's process is in a sandbox, once it's known: a sandboxed item's icon file
    /// is never opened.
    pub(crate) sandboxed: Option<bool>,
    /// The item announced a new icon, so a file it names is read again.
    pub(crate) files_stale: bool,
}

impl Tracked {
    pub(crate) fn new(address: Address, owner: OwnedUniqueName) -> Self {
        Self {
            key: address.key(),
            address,
            owner,
            item: None,
            menu: None,
            typed: Typed::default(),
            typed_read: false,
            typing: false,
            typing_queued: Vec::new(),
            sandboxed: None,
            files_stale: false,
        }
    }

    /// The files the item's icons name (an absolute path or a `file://` URL), each once; with an
    /// `IconThemePath`, also the names to look up in it.
    pub(crate) fn file_names(&self) -> Vec<String> {
        let has_theme_path = self
            .item
            .as_ref()
            .is_some_and(|item| item.icon_theme_path.is_some());
        let mut names: Vec<String> = Vec::new();
        for icon in self.item.iter().flat_map(|item| {
            [&item.icon, &item.attention_icon, &item.overlay_icon]
                .into_iter()
                .flatten()
        }) {
            let loadable = atria_pictures::file_path(&icon.name).is_some()
                || (has_theme_path && !icon.name.is_empty());
            if loadable && !names.contains(&icon.name) {
                names.push(icon.name.clone());
            }
        }
        names
    }

    /// Whether `owner` and `path` are this item's.
    pub(crate) fn is_at(&self, owner: &str, path: &str) -> bool {
        self.owner.as_str() == owner && self.address.path.as_str() == path
    }

    /// Takes what the mirror holds of the item now: the published form, whose pictures stay the
    /// earlier allocation while they didn't change ([`Typed::set`]), and its menu. Unpublished
    /// while the mirror has not read the item, or its pixmaps are not read.
    pub(crate) fn read(&mut self, mirror: &Mirror) {
        if !self.typed_read {
            return;
        }
        let Some(props) = mirror.get(self.owner.inner(), &self.address.path, ITEM_INTERFACE) else {
            return;
        };
        let (item, menu) = item_of(self.key.clone(), props, &self.typed);
        self.item = Some(item);
        self.menu = menu;
    }
}

/// The item the properties describe, and the object path of its dbusmenu. A property that is
/// missing or of another type takes its default: libappindicator's items, for one, have no
/// `ItemIsMenu` and no tooltip. The pixmaps are `pictures`, which the mirror doesn't hold.
pub(crate) fn item_of(
    key: ItemKey,
    props: &Props,
    typed: &Typed,
) -> (Item, Option<OwnedObjectPath>) {
    // a file the icon names, loaded, replaces the pixmap the item sent
    let icon_of = |name: &str, pixels: &Option<Pixels>| {
        let named = props.get::<String>(name);
        let file = named.as_deref().and_then(|named| typed.file(named));
        icon(named.clone(), file.or(pixels.as_ref()).cloned())
    };
    let menu = props.get::<OwnedObjectPath>("Menu").filter(is_menu);
    let item = Item {
        key,
        id: bounded_line(
            props.get::<String>("Id").unwrap_or_default(),
            MAX_NAME_CHARS,
        ),
        category: category(props.get::<String>("Category").as_deref()),
        status: typed
            .status
            .unwrap_or_else(|| status(props.get::<String>("Status").as_deref())),
        title: bounded_line(
            props.get::<String>("Title").unwrap_or_default(),
            MAX_NAME_CHARS,
        ),
        tooltip: typed.tooltip.clone(),
        icon: icon_of("IconName", &typed.icon),
        attention_icon: icon_of("AttentionIconName", &typed.attention),
        overlay_icon: icon_of("OverlayIconName", &typed.overlay),
        icon_theme_path: props
            .get::<String>("IconThemePath")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        has_menu: menu.is_some(),
        item_is_menu: props.get("ItemIsMenu").unwrap_or(false),
    };
    (item, menu)
}

/// Whether `Menu` names a menu: libappindicator's items without one say `/NO_DBUSMENU`, and some
/// others `/`.
fn is_menu(path: &OwnedObjectPath) -> bool {
    let path = path.as_str();
    path != "/" && !path.starts_with("/NO_DBUSMENU")
}

fn category(category: Option<&str>) -> Category {
    match category {
        Some("Communications") => Category::Communications,
        Some("SystemServices") => Category::SystemServices,
        Some("Hardware") => Category::Hardware,
        _ => Category::ApplicationStatus,
    }
}

/// The status a name stands for; an unknown one is active.
pub(crate) fn status(status: Option<&str>) -> Status {
    match status {
        Some("Passive") => Status::Passive,
        Some("NeedsAttention") => Status::NeedsAttention,
        _ => Status::Active,
    }
}

/// An icon from a name and pixmaps, either of which may be missing. `None` when both are.
fn icon(name: Option<String>, pixels: Option<Pixels>) -> Option<Icon> {
    let name = name.unwrap_or_default();
    (!name.is_empty() || pixels.is_some()).then_some(Icon { name, pixels })
}

/// A property read typed, as the item answered, before it is deserialized.
#[derive(Debug)]
pub(crate) enum Fetched {
    /// The reply, whose body is read off the services thread.
    Reply(Message),
    /// The item answered an error for it.
    Absent,
    /// The reply is over the byte cap and is never read.
    Oversized,
}

/// Reads the properties `names` of the item at `path` on `owner` with one `Get` each, and leaves
/// the replies undeserialized: [`decode`] reads them on the blocking pool. An error answer from
/// the item is [`Fetched::Absent`], a reply over `cap` bytes ([`MAX_PIXMAP_BYTES`] outside tests)
/// [`Fetched::Oversized`].
///
/// Errors when the item can't be reached.
pub(crate) async fn fetch_typed(
    connection: &Connection,
    owner: &str,
    path: &str,
    names: &[&'static str],
    cap: usize,
) -> zbus::Result<Vec<(&'static str, Fetched)>> {
    let mut fetched = Vec::with_capacity(names.len());
    for &name in names {
        let body = (ITEM_INTERFACE, name);
        let reply = match connection
            .call_method(Some(owner), path, Some(PROPERTIES), "Get", &body)
            .await
        {
            Ok(reply) if reply.body().len() > cap => {
                debug!(name, "an item's property is over the byte cap");
                Fetched::Oversized
            }
            Ok(reply) => Fetched::Reply(reply),
            Err(zbus::Error::MethodError(..) | zbus::Error::FDO(_)) => Fetched::Absent,
            Err(error) => return Err(error),
        };
        fetched.push((name, reply));
    }
    Ok(fetched)
}

/// Deserializes what [`fetch_typed`] read, straight into pixmaps or a tooltip, and picks each
/// pixmap for `size` pixels ([`best_pixmap`]). A property the item answered an error for, or of
/// another type, or over the cap, is missing: no pixels, an empty tooltip. Takes long enough to
/// keep off the services thread.
///
/// Errors when the item sends what doesn't read.
pub(crate) fn decode(fetched: &[(&'static str, Fetched)], size: u32) -> zbus::Result<Vec<Read>> {
    let mut read = Vec::with_capacity(fetched.len());
    for (name, fetched) in fetched {
        let Fetched::Reply(reply) = fetched else {
            read.push(missing(name));
            continue;
        };
        let body = reply.body();
        if *name == "ToolTip" {
            let tooltip = body.deserialize::<Lenient<RawTooltip<'_>>>()?.0;
            read.push(Read::Tooltip(tooltip.map(shown).unwrap_or_default()));
        } else {
            let pixmaps = body.deserialize::<Lenient<Vec<Pixmap<'_>>>>()?.0;
            let pixels = pixmaps.and_then(|pixmaps| {
                best_pixmap(&pixmaps, size).and_then(|pixels| pixels.shrunk(MAX_PIXMAP_SIDE))
            });
            read.push(Read::Pixmap(name, pixels));
        }
    }
    Ok(read)
}

fn missing(name: &'static str) -> Read {
    if name == "ToolTip" {
        Read::Tooltip(Tooltip::default())
    } else {
        Read::Pixmap(name, None)
    }
}

/// The pixmap to show at `size` pixels, converted to [`Pixels`]: the smallest whose shorter side
/// is at least `size`, or the largest when none is that big. Pixmaps whose data doesn't fill
/// their size are skipped. `None` when no pixmap is left.
pub(crate) fn best_pixmap(pixmaps: &[Pixmap<'_>], size: u32) -> Option<Pixels> {
    let mut best: Option<(&Pixmap<'_>, u32, u32)> = None;
    for pixmap in pixmaps {
        let Some((width, height)) = pixmap.size() else {
            continue;
        };
        let shorter = width.min(height);
        let better = best.is_none_or(|(_, best_width, best_height)| {
            let best_shorter = best_width.min(best_height);
            if best_shorter >= size {
                (size..best_shorter).contains(&shorter)
            } else {
                shorter > best_shorter
            }
        });
        if better {
            best = Some((pixmap, width, height));
        }
    }
    let (pixmap, width, height) = best?;
    argb_to_pixels(width, height, pixmap.argb)
}

impl Pixmap<'_> {
    /// Its width and height, when both are positive and its data fills them.
    fn size(&self) -> Option<(u32, u32)> {
        let width = u32::try_from(self.width).ok().filter(|&width| width > 0)?;
        let height = u32::try_from(self.height)
            .ok()
            .filter(|&height| height > 0)?;
        let length = byte_length(width, height)?;
        (self.argb.len() >= length).then_some((width, height))
    }
}

fn byte_length(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)
}

/// Converts ARGB32 in network byte order (alpha, red, green, blue), how items send pixmaps, into
/// [`Pixels`], which hold the alpha premultiplied. The alpha isn't premultiplied in what items
/// send. Bytes after the last pixel are ignored.
///
/// `None` when either side is 0 or the data is too short.
pub(crate) fn argb_to_pixels(width: u32, height: u32, argb: &[u8]) -> Option<Pixels> {
    let argb = argb.get(..byte_length(width, height)?)?;
    let mut rgba = Vec::with_capacity(argb.len());
    for &[alpha, red, green, blue] in argb.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[red, green, blue, alpha]);
    }
    Pixels::from_straight_alpha(width, height, rgba)
}

/// A method of the item interface the user's input calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Call {
    Activate {
        x: i32,
        y: i32,
    },
    SecondaryActivate {
        x: i32,
        y: i32,
    },
    ContextMenu {
        x: i32,
        y: i32,
    },
    Scroll {
        delta: i32,
        orientation: &'static str,
    },
}

impl Call {
    pub(crate) fn method(self) -> &'static str {
        match self {
            Self::Activate { .. } => "Activate",
            Self::SecondaryActivate { .. } => "SecondaryActivate",
            Self::ContextMenu { .. } => "ContextMenu",
            Self::Scroll { .. } => "Scroll",
        }
    }

    /// Calls it on the item at `path` on `owner` and waits for the answer.
    pub(crate) async fn send(
        self,
        connection: &Connection,
        owner: &str,
        path: &str,
    ) -> zbus::Result<()> {
        let method = self.method();
        let destination = Some(owner);
        let interface = Some(ITEM_INTERFACE);
        match self {
            Self::Activate { x, y }
            | Self::SecondaryActivate { x, y }
            | Self::ContextMenu { x, y } => {
                connection
                    .call_method(destination, path, interface, method, &(x, y))
                    .await
            }
            Self::Scroll { delta, orientation } => {
                connection
                    .call_method(destination, path, interface, method, &(delta, orientation))
                    .await
            }
        }
        .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use zbus::{ObjectPath, Variant};

    use super::*;

    fn props<const N: usize>(entries: [(&str, Variant<'static>); N]) -> Props {
        Props::from_entries(entries)
    }

    fn read(entries: Vec<(&str, Variant<'static>)>) -> (Item, Option<OwnedObjectPath>) {
        item_of(
            ItemKey("test".into()),
            &Props::from_entries(entries),
            &Typed::default(),
        )
    }

    fn nothing() -> Item {
        read(Vec::new()).0
    }

    fn pixmap(width: i32, height: i32, argb: &[u8]) -> Pixmap<'_> {
        Pixmap {
            width,
            height,
            argb,
        }
    }

    proptest! {
        #[test]
        fn pixmaps_of_any_size_are_read_without_panicking_and_allocate_what_their_data_backs(
            sizes in proptest::collection::vec(
                (prop_oneof![-2_i32..12, any::<i32>()], prop_oneof![-2_i32..12, any::<i32>()]),
                0..4,
            ),
            data in proptest::collection::vec(any::<u8>(), 0..300),
            size in prop_oneof![0_u32..40, any::<u32>()],
        ) {
            let pixmaps: Vec<_> = sizes
                .into_iter()
                .map(|(width, height)| pixmap(width, height, &data))
                .collect();
            if let Some(pixels) = best_pixmap(&pixmaps, size) {
                prop_assert!(pixels.rgba().len() <= data.len());
            }
        }
    }

    #[test]
    fn addresses_are_a_path_on_the_sender_a_name_and_path_or_a_name() {
        let parse =
            |service, sender| Address::parse(service, sender).map(|address| address.key().0);
        assert_eq!(
            parse("/org/ayatana/NotificationItem/app", Some(":1.42")).as_deref(),
            Some(":1.42/org/ayatana/NotificationItem/app")
        );
        assert_eq!(
            parse(":1.42/StatusNotifierItem", None).as_deref(),
            Some(":1.42/StatusNotifierItem")
        );
        assert_eq!(
            parse("org.kde.StatusNotifierItem-7-1", Some(":1.9")).as_deref(),
            Some("org.kde.StatusNotifierItem-7-1/StatusNotifierItem")
        );
        assert_eq!(parse("/no/sender", None), None);
        assert_eq!(parse("", Some(":1.9")), None);
        assert_eq!(parse("not a name", Some(":1.9")), None);
        assert_eq!(parse("org.example.App/bad//path", None), None);
    }

    #[test]
    fn all_properties_are_read_by_name_and_converted() {
        let (item, menu) = read(vec![
            ("Id", Variant::from("nm-applet")),
            ("Category", Variant::from("Hardware")),
            ("Title", Variant::from("Network")),
            ("Status", Variant::from("NeedsAttention")),
            ("IconName", Variant::from("network-wireless")),
            ("AttentionIconName", Variant::from("network-error")),
            ("OverlayIconName", Variant::from("")),
            ("IconThemePath", Variant::from("/opt/app/icons")),
            ("ItemIsMenu", Variant::from(true)),
            (
                "Menu",
                Variant::from(ObjectPath::try_from("/MenuBar").unwrap()),
            ),
            ("XAyatanaLabel", Variant::from("ignored")),
        ]);
        assert_eq!(item.id, "nm-applet");
        assert_eq!(item.category, Category::Hardware);
        assert_eq!(item.title, "Network");
        assert_eq!(item.status, Status::NeedsAttention);
        let icon = item.icon.unwrap();
        assert_eq!(icon.name, "network-wireless");
        assert_eq!(icon.pixels, None);
        assert_eq!(item.attention_icon.unwrap().name, "network-error");
        assert_eq!(item.overlay_icon, None);
        assert_eq!(item.icon_theme_path, Some(PathBuf::from("/opt/app/icons")));
        assert_eq!(
            item.tooltip,
            Tooltip::default(),
            "the mirror doesn't hold it"
        );
        assert!(item.has_menu && item.item_is_menu);
        assert_eq!(menu.unwrap().as_str(), "/MenuBar");
    }

    #[test]
    fn missing_or_mistyped_properties_take_their_defaults() {
        let (item, menu) = read(vec![
            ("Status", Variant::from(2_u32)),
            ("Category", Variant::from("SomethingNew")),
            ("ItemIsMenu", Variant::from("yes")),
            ("Menu", Variant::from("/not/an/object/path/type")),
        ]);
        assert_eq!(item, nothing());
        assert_eq!(item.category, Category::ApplicationStatus);
        assert_eq!(item.status, Status::Active);
        assert_eq!(menu, None);
    }

    #[test]
    fn libappindicator_without_a_menu_has_none() {
        for path in ["/NO_DBUSMENU", "/"] {
            let (item, menu) = read(vec![(
                "Menu",
                Variant::from(ObjectPath::try_from(path).unwrap()),
            )]);
            assert!(!item.has_menu, "{path}");
            assert_eq!(menu, None);
        }
    }

    #[test]
    fn a_property_missing_from_the_mirror_is_reset_not_kept() {
        let (old, _) = read(vec![("Title", Variant::from("Old"))]);
        assert_eq!(old.title, "Old");
        let (item, _) = item_of(ItemKey("test".into()), &props([]), &Typed::default());
        assert_eq!(item.title, "");
    }

    #[test]
    fn a_read_that_finds_the_same_pictures_keeps_their_allocation() {
        let pixels = argb_to_pixels(1, 1, &[0xff, 1, 2, 3]).unwrap();
        let mut pictures = Typed::default();
        pictures.set(Read::Pixmap("IconPixmap", Some(pixels)));
        let item = |pictures: &Typed, title: &str| {
            item_of(
                ItemKey("test".into()),
                &Props::from_entries([("Title", Variant::from(title.to_owned()))]),
                pictures,
            )
            .0
        };
        let old = item(&pictures, "Old");
        assert_eq!(
            old.icon.as_ref().unwrap().pixels.as_ref().unwrap().rgba(),
            [1, 2, 3, 0xff]
        );
        let before = pictures.clone();
        pictures.set(Read::Pixmap(
            "IconPixmap",
            argb_to_pixels(1, 1, &[0xff, 1, 2, 3]),
        ));
        assert_eq!(pictures, before);
        let new = item(&pictures, "New");
        assert_eq!(new.title, "New");
        let shared = |item: &Item| {
            item.icon
                .as_ref()
                .unwrap()
                .pixels
                .as_ref()
                .unwrap()
                .rgba()
                .as_ptr()
        };
        assert_eq!(shared(&old), shared(&new));
        pictures.set(Read::Pixmap("IconPixmap", None));
        assert_eq!(item(&pictures, "New").icon, None);
    }

    #[test]
    fn the_status_a_signal_carried_wins_over_the_mirrors() {
        let entries = [("Status", Variant::from("Active"))];
        let mut typed = Typed::default();
        let (item, _menu) = item_of(ItemKey("test".into()), &props(entries.clone()), &typed);
        assert_eq!(item.status, Status::Active);
        typed.status = Some(status(Some("Passive")));
        let (item, _menu) = item_of(ItemKey("test".into()), &props(entries), &typed);
        assert_eq!(item.status, Status::Passive);
        // an item that dropped its object has no status in the mirror at all
        let (item, _menu) = item_of(ItemKey("test".into()), &props([]), &typed);
        assert_eq!(item.status, Status::Passive);
    }

    #[test]
    fn an_item_is_shown_once_the_mirror_has_read_it() {
        let owner = OwnedUniqueName::try_from(":1.5").unwrap();
        let address = Address::parse(":1.5/StatusNotifierItem", None).unwrap();
        let mut tracked = Tracked::new(address, owner.clone());
        let mut mirror = Mirror::detached();
        tracked.typed_read = true;
        tracked.read(&mirror);
        assert_eq!(tracked.item, None);

        mirror.fill(
            owner.inner(),
            &ObjectPath::try_from("/StatusNotifierItem").unwrap(),
            ITEM_INTERFACE,
            [
                ("Title", Variant::from("Chat")),
                (
                    "Menu",
                    Variant::from(ObjectPath::try_from("/MenuBar").unwrap()),
                ),
            ],
        );
        tracked.typed_read = false;
        tracked.read(&mirror);
        assert_eq!(tracked.item, None, "not before the pixmaps are read");
        tracked.typed_read = true;
        tracked.read(&mirror);
        let item = tracked.item.as_ref().unwrap();
        assert_eq!(item.title, "Chat");
        assert_eq!(item.key.0, ":1.5/StatusNotifierItem");
        assert!(item.has_menu);
        assert_eq!(tracked.menu.as_ref().unwrap().as_str(), "/MenuBar");
        assert!(tracked.is_at(":1.5", "/StatusNotifierItem"));
        assert!(!tracked.is_at(":1.6", "/StatusNotifierItem"));
    }

    #[test]
    fn signals_name_their_properties() {
        let names = |member| {
            Groups::for_signal(member)
                .map(Groups::names)
                .unwrap_or_default()
        };
        assert_eq!(names("NewIcon"), ["IconName", "IconThemePath"]);
        assert_eq!(
            Groups::for_signal("NewIcon").unwrap().typed_names(),
            ["IconPixmap"]
        );
        assert_eq!(names("NewToolTip"), Vec::<&str>::new());
        assert_eq!(
            Groups::for_signal("NewToolTip").unwrap().typed_names(),
            ["ToolTip"]
        );
        assert_eq!(names("XAyatanaNewLabel"), Vec::<&str>::new());
        let both = Groups::TITLE.with(Groups::STATUS);
        assert_eq!(both.names(), ["Title", "Status"]);
        assert_eq!(Groups::default().names(), Vec::<&str>::new());
    }

    #[test]
    fn argb_in_network_order_becomes_premultiplied_rgba() {
        let pixels =
            argb_to_pixels(2, 1, &[0xff, 0x10, 0x20, 0x30, 0x80, 0xff, 0x80, 0x00]).unwrap();
        assert_eq!(
            pixels.rgba(),
            [0x10, 0x20, 0x30, 0xff, 0x80, 0x40, 0x00, 0x80]
        );
        // extra bytes are ignored, missing ones aren't made up
        assert_eq!(
            argb_to_pixels(1, 1, &[0xff, 2, 3, 4, 5]).unwrap().rgba(),
            [2, 3, 4, 0xff]
        );
        assert!(argb_to_pixels(1, 1, &[1, 2, 3]).is_none());
        assert!(argb_to_pixels(0, 1, &[]).is_none());
    }

    #[test]
    fn the_best_pixmap_is_the_smallest_at_least_as_big_or_else_the_largest() {
        let data = vec![0; 64 * 64 * 4];
        let square = |side: i32| {
            let length = usize::try_from(side * side * 4).unwrap();
            pixmap(side, side, &data[..length])
        };
        let sizes = [square(16), square(64), square(32), square(48)];
        let width = |size| best_pixmap(&sizes, size).map(|pixels| pixels.width());
        assert_eq!(width(43), Some(48));
        assert_eq!(width(32), Some(32));
        assert_eq!(width(1), Some(16));
        assert_eq!(width(100), Some(64));
        assert_eq!(best_pixmap(&[], 32), None);
    }

    #[test]
    fn pixmaps_that_dont_fill_their_size_are_skipped() {
        let data = [0; 256];
        let pixmaps = [
            pixmap(64, 64, &data[..64]),
            pixmap(-1, 4, &[]),
            pixmap(i32::MAX, i32::MAX, &[]),
            pixmap(8, 8, &data),
        ];
        assert_eq!(best_pixmap(&pixmaps, 32).unwrap().width(), 8);
    }

    #[test]
    fn the_id_is_bounded() {
        let (item, _menu) = read(vec![("Id", Variant::from("i".repeat(100_000)))]);
        assert_eq!(item.id.chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn the_title_is_bounded_and_cleaned() {
        let (item, _menu) = read(vec![(
            "Title",
            Variant::from(format!("{}\u{202e}\nx", "t".repeat(100_000))),
        )]);
        assert_eq!(item.title.chars().count(), MAX_NAME_CHARS);
        assert!(!item.title.contains(['\u{202e}', '\n']));
    }

    #[test]
    fn a_tooltip_is_bounded_and_cleaned() {
        let tooltip = shown(RawTooltip {
            title: format!("T\u{202e}\n{}", "t".repeat(100_000)),
            text: format!("line\n{}", "x".repeat(100_000)),
            _icon_name: String::new(),
            _icon_pixmap: Vec::new(),
        });
        assert_eq!(tooltip.title.chars().count(), MAX_NAME_CHARS);
        assert!(tooltip.title.starts_with("T "));
        assert_eq!(tooltip.text.chars().count(), MAX_TEXT_CHARS);
        assert!(tooltip.text.starts_with("line\nxx"));
    }

    #[test]
    fn the_mirror_takes_a_pixmap_and_a_megabyte_of_strings() {
        assert_eq!(MAX_MIRRORED_BYTES, MAX_PIXMAP_BYTES + 1024 * 1024);
    }

    #[test]
    fn each_signal_makes_its_own_properties_stale() {
        for (signal, expected) in [
            ("NewTitle", vec!["Title"]),
            ("NewIcon", vec!["IconName", "IconPixmap", "IconThemePath"]),
            (
                "NewIconThemePath",
                vec!["IconName", "IconPixmap", "IconThemePath"],
            ),
            (
                "NewAttentionIcon",
                vec!["AttentionIconName", "AttentionIconPixmap"],
            ),
            (
                "NewOverlayIcon",
                vec!["OverlayIconName", "OverlayIconPixmap"],
            ),
            ("NewToolTip", vec!["ToolTip"]),
            ("NewStatus", vec!["Status"]),
            ("NewMenu", vec!["ItemIsMenu", "Menu"]),
        ] {
            let groups = Groups::for_signal(signal).unwrap();
            let mut names = groups.names();
            names.extend(groups.typed_names());
            names.sort_unstable();
            assert_eq!(names, expected, "{signal}");
        }
        assert_eq!(Groups::for_signal("XAyatanaNewLabel"), None);
    }

    #[test]
    fn only_the_icon_signals_make_an_icon_stale() {
        for (signal, icon) in [
            ("NewIcon", true),
            ("NewIconThemePath", true),
            ("NewAttentionIcon", true),
            ("NewOverlayIcon", true),
            ("NewTitle", false),
            ("NewToolTip", false),
            ("NewStatus", false),
            ("NewMenu", false),
        ] {
            let groups = Groups::for_signal(signal).unwrap();
            assert_eq!(groups.has_icon(), icon, "{signal}");
        }
        let title = Groups::for_signal("NewTitle").unwrap();
        let overlay = Groups::for_signal("NewOverlayIcon").unwrap();
        assert!(title.with(overlay).has_icon());
        assert!(!Groups::default().has_icon());
    }

    #[test]
    fn a_typed_read_fills_the_slot_of_its_pixmap() {
        let pixels = argb_to_pixels(1, 1, &[0xff, 1, 2, 3]).unwrap();
        for name in ["IconPixmap", "AttentionIconPixmap", "OverlayIconPixmap"] {
            let mut typed = Typed::default();
            typed.set(Read::Pixmap(name, Some(pixels.clone())));
            let slots = [&typed.icon, &typed.attention, &typed.overlay];
            let filled: Vec<bool> = slots.iter().map(|slot| slot.is_some()).collect();
            let expected = match name {
                "IconPixmap" => [true, false, false],
                "AttentionIconPixmap" => [false, true, false],
                _ => [false, false, true],
            };
            assert_eq!(filled, expected, "{name}");
        }
    }

    fn tracked_with(icons: [Option<&str>; 3], theme_path: Option<&str>) -> Tracked {
        let address = Address::parse(":1.5/StatusNotifierItem", None).unwrap();
        let mut tracked = Tracked::new(address, OwnedUniqueName::try_from(":1.5").unwrap());
        let [icon, attention_icon, overlay_icon] = icons.map(|name| {
            name.map(|name| Icon {
                name: name.to_owned(),
                pixels: None,
            })
        });
        tracked.item = Some(Item {
            icon,
            attention_icon,
            overlay_icon,
            icon_theme_path: theme_path.map(PathBuf::from),
            ..nothing()
        });
        tracked
    }

    #[test]
    fn only_icon_names_that_name_files_are_loaded_without_a_theme_path() {
        let tracked = tracked_with(
            [Some("/opt/a.png"), Some("file:///opt/b.png"), Some("plain")],
            None,
        );
        assert_eq!(tracked.file_names(), ["/opt/a.png", "file:///opt/b.png"]);
    }

    #[test]
    fn a_theme_path_makes_every_named_icon_loadable_once() {
        let tracked = tracked_with([Some("plain"), Some("plain"), Some("")], Some("/opt/icons"));
        assert_eq!(tracked.file_names(), ["plain"]);
        let tracked = tracked_with([Some("/opt/a.png"), Some("/opt/a.png"), None], None);
        assert_eq!(tracked.file_names(), ["/opt/a.png"]);
    }

    #[test]
    fn a_category_is_read_by_its_name() {
        assert_eq!(category(Some("Communications")), Category::Communications);
        assert_eq!(category(Some("SystemServices")), Category::SystemServices);
        assert_eq!(category(Some("Hardware")), Category::Hardware);
        assert_eq!(category(None), Category::ApplicationStatus);
    }

    #[test]
    fn of_equal_pixmaps_the_first_is_kept() {
        let first = [0xff, 1, 2, 3];
        let second = [0xff, 4, 5, 6];
        let pixmaps = [pixmap(1, 1, &first), pixmap(1, 1, &second)];
        for size in [1, 16] {
            let pixels = best_pixmap(&pixmaps, size).unwrap();
            assert_eq!(pixels.rgba(), [1, 2, 3, 0xff], "size {size}");
        }
    }

    #[test]
    fn a_pixmap_with_a_side_of_zero_is_skipped() {
        let data = [0xff, 1, 2, 3];
        for empty in [pixmap(0, 4, &[]), pixmap(4, 0, &[])] {
            let pixmaps = [empty, pixmap(1, 1, &data)];
            let pixels = best_pixmap(&pixmaps, 0).unwrap();
            assert_eq!(pixels.rgba(), [1, 2, 3, 0xff]);
        }
    }
}
