//! Fake tray items on the session bus, each an application's `StatusNotifierItem` on a connection
//! of its own: an icon by name or as pixels, a tooltip, and a dbusmenu with entries, separators,
//! checkboxes, radio groups, and submenus. Each registers with the watcher whenever something
//! takes the watcher's name, as applications do. Clicking a checkbox or a radio entry toggles it
//! and says so with `ItemsPropertiesUpdated`, as libdbusmenu does; activating an item that needs
//! attention makes it active again.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Deserialize;
use tracing::debug;
use zbus::message::Type;
use zbus::{MatchRule, MessageStream, OwnedVariant, Variant};

use crate::Error;
use crate::bus::{self, Call, INVALID_ARGS, Method, Reply, Served, Spec, Tree, path_value, props};
use crate::control::{Boxed, Fake, Part, Registry};
use crate::faults::Tape;
use crate::image::{self, Colour};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/MenuBar";
/// The sizes of a pixmap icon, as applications offer several.
const SIZES: [u32; 4] = [16, 22, 32, 48];

/// One `[[tray]]` item.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    id: String,
    title: String,
    #[serde(default)]
    category: Category,
    #[serde(default)]
    status: Status,
    /// An icon from the theme.
    icon_name: Option<String>,
    /// Without a name: an icon as pixels, a disc of this colour.
    icon_colour: Option<Colour>,
    /// Shown while it needs attention.
    attention_icon_name: Option<String>,
    #[serde(default)]
    tooltip: String,
    #[serde(default)]
    tooltip_body: String,
    #[serde(default)]
    menu: Vec<EntryScenario>,
    /// Offers only its menu: a primary click is for the menu, as with nm-applet.
    #[serde(default)]
    item_is_menu: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Category {
    #[default]
    ApplicationStatus,
    Communications,
    SystemServices,
    Hardware,
}

impl Category {
    fn sni(self) -> &'static str {
        match self {
            Self::ApplicationStatus => "ApplicationStatus",
            Self::Communications => "Communications",
            Self::SystemServices => "SystemServices",
            Self::Hardware => "Hardware",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Status {
    Passive,
    #[default]
    Active,
    NeedsAttention,
}

impl Status {
    fn sni(self) -> &'static str {
        match self {
            Self::Passive => "Passive",
            Self::Active => "Active",
            Self::NeedsAttention => "NeedsAttention",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct EntryScenario {
    #[serde(default)]
    label: String,
    #[serde(default)]
    separator: bool,
    /// A checkbox, ticked or not.
    checkbox: Option<bool>,
    /// A radio entry, chosen or not; the radio entries of one menu are a group.
    radio: Option<bool>,
    #[serde(default = "bus::yes")]
    enabled: bool,
    icon_name: Option<String>,
    #[serde(default)]
    submenu: Vec<EntryScenario>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Standard,
    Separator,
    Checkbox(bool),
    Radio(bool),
}

#[derive(Debug)]
struct Entry {
    parent: usize,
    label: String,
    kind: Kind,
    enabled: bool,
    icon_name: Option<String>,
    children: Vec<usize>,
}

type Pixmap = (i32, i32, Vec<u8>);

#[derive(Debug)]
pub(crate) struct Model {
    id: String,
    title: String,
    category: Category,
    status: Status,
    icon_name: String,
    pixmaps: Vec<Pixmap>,
    attention_icon_name: String,
    tooltip: String,
    tooltip_body: String,
    /// The menu by id; 0 is its root.
    entries: Vec<Entry>,
    revision: u32,
    item_is_menu: bool,
}

impl Model {
    fn new(item: Scenario) -> Self {
        let pixmaps = match (&item.icon_name, item.icon_colour) {
            (None, Some(colour)) => SIZES
                .into_iter()
                .map(|side| {
                    let side_i32 = i32::try_from(side).unwrap_or_default();
                    (side_i32, side_i32, image::disc(side, colour))
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut model = Self {
            tooltip: if item.tooltip.is_empty() {
                item.title.clone()
            } else {
                item.tooltip
            },
            item_is_menu: item.item_is_menu,
            id: item.id,
            title: item.title,
            category: item.category,
            status: item.status,
            icon_name: item.icon_name.unwrap_or_default(),
            pixmaps,
            attention_icon_name: item.attention_icon_name.unwrap_or_default(),
            tooltip_body: item.tooltip_body,
            entries: vec![Entry {
                parent: 0,
                label: String::new(),
                kind: Kind::Standard,
                enabled: true,
                icon_name: None,
                children: Vec::new(),
            }],
            revision: 1,
        };
        model.add(0, item.menu);
        model
    }

    fn add(&mut self, parent: usize, entries: Vec<EntryScenario>) {
        for entry in entries {
            let id = self.entries.len();
            let kind = match (entry.separator, entry.checkbox, entry.radio) {
                (true, _, _) => Kind::Separator,
                (false, Some(ticked), _) => Kind::Checkbox(ticked),
                (false, None, Some(chosen)) => Kind::Radio(chosen),
                (false, None, None) => Kind::Standard,
            };
            self.entries.push(Entry {
                parent,
                label: entry.label,
                kind,
                enabled: entry.enabled,
                icon_name: entry.icon_name,
                children: Vec::new(),
            });
            if let Some(parent) = self.entries.get_mut(parent) {
                parent.children.push(id);
            }
            self.add(id, entry.submenu);
        }
    }

    /// An entry's properties, as dbusmenu sends them: only those that differ from the defaults.
    fn properties(&self, id: usize) -> HashMap<String, Variant<'static>> {
        let mut properties = HashMap::new();
        let Some(entry) = self.entries.get(id) else {
            return properties;
        };
        if id == 0 {
            properties.insert("children-display".to_owned(), Variant::from("submenu"));
            return properties;
        }
        let mut set = |name: &str, value: Variant<'static>| {
            properties.insert(name.to_owned(), value);
        };
        match entry.kind {
            Kind::Separator => set("type", Variant::from("separator")),
            Kind::Checkbox(ticked) => {
                set("toggle-type", Variant::from("checkmark"));
                set("toggle-state", Variant::from(i32::from(ticked)));
            }
            Kind::Radio(chosen) => {
                set("toggle-type", Variant::from("radio"));
                set("toggle-state", Variant::from(i32::from(chosen)));
            }
            Kind::Standard => {}
        }
        if entry.kind != Kind::Separator {
            set("label", Variant::from(entry.label.clone()));
        }
        if !entry.enabled {
            set("enabled", Variant::from(false));
        }
        if let Some(icon) = &entry.icon_name {
            set("icon-name", Variant::from(icon.clone()));
        }
        if !entry.children.is_empty() {
            set("children-display", Variant::from("submenu"));
        }
        properties
    }

    /// The layout from `id` down, `depth` levels of children deep; -1 for all.
    fn layout(&self, id: usize, depth: i32) -> Layout {
        let children = match (depth, self.entries.get(id)) {
            (0, _) | (_, None) => Vec::new(),
            (_, Some(entry)) => entry
                .children
                .iter()
                .map(|child| Variant::from(self.layout(*child, (depth - 1).max(-1))))
                .collect(),
        };
        (wire_id(id), self.properties(id), children)
    }

    /// Clicks an entry: a checkbox toggles, a radio entry is chosen over its group. Returns the
    /// entries whose toggle state changed.
    fn click(&mut self, id: usize) -> Vec<usize> {
        let Some(entry) = self.entries.get(id) else {
            return Vec::new();
        };
        if !entry.enabled {
            return Vec::new();
        }
        let changed = match entry.kind {
            Kind::Checkbox(ticked) => {
                if let Some(entry) = self.entries.get_mut(id) {
                    entry.kind = Kind::Checkbox(!ticked);
                }
                vec![id]
            }
            Kind::Radio(_) => {
                let group: Vec<usize> = self
                    .entries
                    .get(entry.parent)
                    .map(|parent| parent.children.clone())
                    .unwrap_or_default();
                let mut changed = Vec::new();
                for member in group {
                    if let Some(sibling) = self.entries.get_mut(member)
                        && let Kind::Radio(chosen) = sibling.kind
                        && chosen != (member == id)
                    {
                        sibling.kind = Kind::Radio(member == id);
                        changed.push(member);
                    }
                }
                changed
            }
            Kind::Standard | Kind::Separator => Vec::new(),
        };
        if !changed.is_empty() {
            self.revision += 1;
        }
        changed
    }
}

/// An entry and its children, as dbusmenu's `(ia{sv}av)`.
type Layout = (
    i32,
    HashMap<String, Variant<'static>>,
    Vec<Variant<'static>>,
);

fn wire_id(id: usize) -> i32 {
    i32::try_from(id).unwrap_or(i32::MAX)
}

fn render(model: &Model) -> Tree {
    let mut tree = Tree::default();
    let no_pixmaps = || Variant::from(Vec::<Pixmap>::new());
    tree.add(
        ITEM_PATH,
        ITEM,
        props([
            ("Category", Variant::from(model.category.sni())),
            ("Id", Variant::from(model.id.clone())),
            ("Title", Variant::from(model.title.clone())),
            ("Status", Variant::from(model.status.sni())),
            ("WindowId", Variant::from(0_i32)),
            ("IconName", Variant::from(model.icon_name.clone())),
            ("IconPixmap", Variant::from(model.pixmaps.clone())),
            ("IconThemePath", Variant::from("")),
            ("OverlayIconName", Variant::from("")),
            ("OverlayIconPixmap", no_pixmaps()),
            (
                "AttentionIconName",
                Variant::from(model.attention_icon_name.clone()),
            ),
            ("AttentionIconPixmap", no_pixmaps()),
            ("AttentionMovieName", Variant::from("")),
            (
                "ToolTip",
                Variant::from((
                    String::new(),
                    Vec::<Pixmap>::new(),
                    model.tooltip.clone(),
                    model.tooltip_body.clone(),
                )),
            ),
            ("ItemIsMenu", Variant::from(model.item_is_menu)),
            ("Menu", path_value(MENU_PATH)),
        ]),
    );
    tree.add(
        MENU_PATH,
        MENU,
        props([
            ("Version", Variant::from(3_u32)),
            ("TextDirection", Variant::from("ltr")),
            ("Status", Variant::from("normal")),
            ("IconThemePath", Variant::from(Vec::<String>::new())),
        ]),
    );
    tree
}

const METHODS: &[Method] = &[
    Method::new(ITEM, "Activate", &["i", "i"], &[]),
    Method::new(ITEM, "SecondaryActivate", &["i", "i"], &[]),
    Method::new(ITEM, "ContextMenu", &["i", "i"], &[]),
    Method::new(ITEM, "Scroll", &["i", "s"], &[]),
    Method::new(MENU, "GetLayout", &["i", "i", "as"], &["u", "(ia{sv}av)"]),
    Method::new(MENU, "GetGroupProperties", &["ai", "as"], &["a(ia{sv})"]),
    Method::new(MENU, "GetProperty", &["i", "s"], &["v"]),
    Method::new(MENU, "Event", &["i", "s", "v", "u"], &[]),
    Method::new(MENU, "EventGroup", &["a(isvu)"], &["ai"]),
    Method::new(MENU, "AboutToShow", &["i"], &["b"]),
    Method::new(MENU, "AboutToShowGroup", &["ai"], &["ai", "ai"]),
];

/// Starts each item on the bus at `address`.
pub(crate) async fn start(
    address: &str,
    items: Vec<Scenario>,
    registry: &Registry,
) -> Result<(), Error> {
    let mut parts: Vec<Arc<dyn Part>> = Vec::new();
    for (number, item) in items.into_iter().enumerate() {
        let (connection, calls) = bus::connect(address).await?;
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender("org.freedesktop.DBus")
            .interface("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .arg(0, WATCHER)
            .build()
            .map_err(|source| Error::Connect {
                address: address.to_owned(),
                source,
            })?;
        let watchers = MessageStream::for_match_rule(rule, &connection, None)
            .await
            .map_err(|source| Error::Connect {
                address: address.to_owned(),
                source,
            })?;
        let served = Served::new(
            connection,
            Model::new(item.clone()),
            Spec {
                name: "tray",
                render,
                methods: METHODS,
                object_manager: None,
                quiet: &[ITEM],
                unannounced: &[],
            },
        );
        bus::serve(Arc::clone(&served), calls, handle);
        let name = format!(
            "org.kde.StatusNotifierItem-{}-{}",
            std::process::id(),
            number + 1
        );
        served.own(&name).await?;
        served.restore_with(move |model| *model = Model::new(item.clone()));
        parts.push(Arc::new(Item {
            served: Arc::clone(&served),
            name: name.clone(),
        }));
        tokio::spawn(register(served, name, watchers));
    }
    registry.register(Fake::new("tray", parts));
    Ok(())
}

/// An item as the control protocol sees it: one that comes back registers with the watcher again,
/// as an application that restarts does.
struct Item {
    served: Arc<Served<Model>>,
    name: String,
}

impl Part for Item {
    fn tape(&self) -> &Tape {
        Part::tape(&*self.served)
    }

    fn vanish(&self) -> Boxed<'_, Result<(), String>> {
        Part::vanish(&*self.served)
    }

    fn back(&self) -> Boxed<'_, Result<(), String>> {
        Box::pin(async move {
            let left = self.served.vanished();
            Part::back(&*self.served).await?;
            if left {
                register_once(&self.served, &self.name).await;
            }
            Ok(())
        })
    }

    #[cfg(test)]
    fn handled(&self) -> Vec<(String, String, String, String)> {
        Part::handled(&*self.served)
    }

    fn reset(&self) -> Boxed<'_, ()> {
        Part::reset(&*self.served)
    }
}

/// Registers the item with the watcher there is.
async fn register_once(served: &Served<Model>, name: &str) {
    let registered = served
        .connection()
        .call_method(
            Some(WATCHER),
            WATCHER_PATH,
            Some(WATCHER),
            "RegisterStatusNotifierItem",
            &(name,),
        )
        .await;
    match registered {
        Ok(_) => debug!(item = name, "registered with the watcher"),
        Err(error) => debug!(item = name, %error, "not registered"),
    }
}

/// Registers with the watcher there is, and again with each that takes its name.
async fn register(served: Arc<Served<Model>>, name: String, mut watchers: MessageStream) {
    let mut present = true;
    loop {
        if present {
            register_once(&served, &name).await;
        }
        let Some(message) = bus::next(&mut watchers).await else {
            return;
        };
        present = message
            .ok()
            .and_then(|message| {
                let (_name, _old, new) = message
                    .body()
                    .deserialize::<(String, String, String)>()
                    .ok()?;
                Some(!new.is_empty())
            })
            .unwrap_or_default();
    }
}

async fn handle(served: Arc<Served<Model>>, call: Call) -> Reply {
    match (call.interface.as_str(), call.member.as_str()) {
        (ITEM, "Activate") => {
            let attended = served
                .change(|model| {
                    let attended = model.status == Status::NeedsAttention;
                    if attended {
                        model.status = Status::Active;
                    }
                    attended
                })
                .await;
            if attended {
                served
                    .emit(ITEM_PATH, ITEM, "NewStatus", &(Status::Active.sni(),))
                    .await;
            }
            call.done()
        }
        (ITEM, "SecondaryActivate" | "ContextMenu" | "Scroll") => call.done(),
        (MENU, "GetLayout") => match call.args::<(i32, i32, Vec<String>)>() {
            Ok((parent, depth, _properties)) => {
                let layout = served.read(|model| {
                    usize::try_from(parent)
                        .ok()
                        .filter(|id| *id < model.entries.len())
                        .map(|id| (model.revision, model.layout(id, depth)))
                });
                match layout {
                    Some(layout) => call.ok(&layout),
                    None => call.fail(INVALID_ARGS, format!("no entry {parent}")),
                }
            }
            Err(reply) => reply,
        },
        (MENU, "GetGroupProperties") => match call.args::<(Vec<i32>, Vec<String>)>() {
            Ok((ids, names)) => call.ok(&served.read(|model| {
                let ids: Vec<usize> = if ids.is_empty() {
                    (0..model.entries.len()).collect()
                } else {
                    ids.into_iter()
                        .filter_map(|id| usize::try_from(id).ok())
                        .filter(|id| *id < model.entries.len())
                        .collect()
                };
                ids.into_iter()
                    .map(|id| {
                        let mut properties = model.properties(id);
                        if !names.is_empty() {
                            properties.retain(|name, _| names.contains(name));
                        }
                        (wire_id(id), properties)
                    })
                    .collect::<Vec<_>>()
            })),
            Err(reply) => reply,
        },
        (MENU, "GetProperty") => match call.args::<(i32, String)>() {
            Ok((id, name)) => {
                let value =
                    served.read(|model| model.properties(usize::try_from(id).ok()?).remove(&name));
                match value {
                    Some(value) => call.ok(&value),
                    None => call.fail(INVALID_ARGS, format!("no property {name} on {id}")),
                }
            }
            Err(reply) => reply,
        },
        (MENU, "Event") => match call.args::<(i32, String, OwnedVariant, u32)>() {
            Ok((id, event, _data, _timestamp)) => {
                if event == "clicked" {
                    click(&served, id).await;
                }
                call.done()
            }
            Err(reply) => reply,
        },
        (MENU, "EventGroup") => match call.args::<(Vec<(i32, String, OwnedVariant, u32)>,)>() {
            Ok((events,)) => {
                for (id, event, _data, _timestamp) in events {
                    if event == "clicked" {
                        click(&served, id).await;
                    }
                }
                call.ok(&Vec::<i32>::new())
            }
            Err(reply) => reply,
        },
        (MENU, "AboutToShow") => call.ok(&false),
        (MENU, "AboutToShowGroup") => call.ok(&(Vec::<i32>::new(), Vec::<i32>::new())),
        _ => call.unknown(),
    }
}

async fn click(served: &Served<Model>, id: i32) {
    let Ok(id) = usize::try_from(id) else {
        return;
    };
    let updated = served
        .change(|model| {
            model
                .click(id)
                .into_iter()
                .map(|id| {
                    let mut properties = model.properties(id);
                    properties.retain(|name, _| name == "toggle-state");
                    (wire_id(id), properties)
                })
                .collect::<Vec<_>>()
        })
        .await;
    if !updated.is_empty() {
        let removed: Vec<(i32, Vec<String>)> = Vec::new();
        served
            .emit(
                MENU_PATH,
                MENU,
                "ItemsPropertiesUpdated",
                &(updated, removed),
            )
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> Model {
        let scenario: Scenario = toml::from_str(
            r##"
            id = "chat"
            title = "Chat"
            icon-colour = "#2e86de"
            [[menu]]
            label = "Open"
            [[menu]]
            separator = true
            [[menu]]
            label = "Mute"
            checkbox = false
            [[menu]]
            label = "Status"
            [[menu.submenu]]
            label = "Online"
            radio = true
            [[menu.submenu]]
            label = "Away"
            radio = false
            "##,
        )
        .unwrap();
        Model::new(scenario)
    }

    #[test]
    fn the_menu_is_numbered_depth_first() {
        let model = item();
        let labels: Vec<&str> = model
            .entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect();
        assert_eq!(labels, ["", "Open", "", "Mute", "Status", "Online", "Away"]);
        assert_eq!(model.entries[4].children, [5, 6]);
        assert_eq!(model.pixmaps.len(), SIZES.len());
    }

    #[test]
    fn a_layout_goes_as_deep_as_asked() {
        let model = item();
        let (id, properties, children) = model.layout(0, 1);
        assert_eq!(id, 0);
        assert!(properties.contains_key("children-display"));
        assert_eq!(children.len(), 4);
        let (_, _, all) = model.layout(0, -1);
        assert_eq!(format!("{all:?}").matches("Online").count(), 1);
        let (_, _, none) = model.layout(0, 0);
        assert_eq!(none.len(), 0);
    }

    #[test]
    fn clicks_toggle_checkboxes_and_choose_radios() {
        let mut model = item();
        assert_eq!(model.click(3), [3]);
        assert_eq!(model.entries[3].kind, Kind::Checkbox(true));
        assert_eq!(model.click(6), [5, 6]);
        assert_eq!(model.entries[5].kind, Kind::Radio(false));
        assert_eq!(model.entries[6].kind, Kind::Radio(true));
        assert_eq!(model.click(1), Vec::<usize>::new());
        assert_eq!(model.revision, 3);
    }
}
