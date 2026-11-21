//! An item's dbusmenu (`com.canonical.dbusmenu`): reading its layout into a flat list of entries,
//! and the calls the user's input makes. Pure apart from the calls, so it's tested without a bus.

use std::io::Cursor;

use atria_core::{MAX_MENU_ENTRIES, MAX_NAME_CHARS, bounded_line};
use atria_dbus::{Lenient, lenient};
use serde::Deserialize;
use zbus::Connection;
use zbus::{Type, Variant};

use crate::state::{Icon, MenuEntry, MenuEntryId, MenuEntryKind, Pixels, Toggle, ToggleState};

pub(crate) const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
/// The menu itself, whose children are the top-level entries.
pub(crate) const ROOT: MenuEntryId = MenuEntryId(0);
/// Decoded icons larger than this (a 256 × 256 RGBA image) aren't decoded: a menu shows them at
/// 16 pt.
const MAX_ICON_BYTES: usize = 1 << 18;
/// The decoded icons of one menu together; entries past it keep their icon name and lose the
/// pixels. The entry cap alone would allow 300 icons of [`MAX_ICON_BYTES`] each.
const MAX_MENU_ICON_BYTES: usize = 1 << 23;
/// The X server time an event happened at, which `Event` carries; there's none on Wayland.
const NO_TIMESTAMP: u32 = 0;

/// A node of the layout `GetLayout` returns, `(ia{sv}av)`: an entry and its children, each a
/// variant holding a node. A child that isn't one is skipped.
#[derive(Debug, Deserialize, Type)]
struct Node {
    id: i32,
    properties: EntryProperties,
    children: Vec<Lenient<Node>>,
}

/// An entry's properties. Missing ones, and ones of the wrong type, take the defaults the
/// specification gives them.
#[derive(Debug, Default, Deserialize, Type)]
#[zbus(signature = "a{sv}")]
#[serde(default)]
struct EntryProperties {
    #[serde(rename = "type", deserialize_with = "lenient")]
    kind: Option<String>,
    #[serde(deserialize_with = "lenient")]
    label: Option<String>,
    #[serde(deserialize_with = "lenient")]
    enabled: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    visible: Option<bool>,
    #[serde(rename = "icon-name", deserialize_with = "lenient")]
    icon_name: Option<String>,
    /// A PNG.
    #[serde(rename = "icon-data", deserialize_with = "lenient")]
    icon_data: Option<Vec<u8>>,
    #[serde(rename = "toggle-type", deserialize_with = "lenient")]
    toggle_type: Option<String>,
    #[serde(rename = "toggle-state", deserialize_with = "lenient")]
    toggle_state: Option<i32>,
    #[serde(rename = "children-display", deserialize_with = "lenient")]
    children_display: Option<String>,
}

/// Reads the whole menu at `path` on `owner` with `GetLayout`, every property of every entry.
///
/// Errors when the menu can't be reached, answers with an error, or sends what doesn't read.
pub(crate) async fn read_layout(
    connection: &Connection,
    owner: &str,
    path: &str,
) -> zbus::Result<Vec<MenuEntry>> {
    let reply = connection
        .call_method(
            Some(owner),
            path,
            Some(MENU_INTERFACE),
            "GetLayout",
            // the whole tree, with every property
            &(ROOT.0, -1_i32, Vec::<&str>::new()),
        )
        .await?;
    let (_revision, root): (u32, Node) = reply.body().deserialize()?;
    Ok(entries(root))
}

/// Tells the menu at `path` on `owner` that the entry `id` is about to show its submenu (or, for
/// [`ROOT`], that the menu opens), so the application can fill it in.
///
/// Returns whether the application says the layout changed. Errors as the call does.
pub(crate) async fn about_to_show(
    connection: &Connection,
    owner: &str,
    path: &str,
    id: MenuEntryId,
) -> zbus::Result<bool> {
    connection
        .call_method(
            Some(owner),
            path,
            Some(MENU_INTERFACE),
            "AboutToShow",
            &(id.0,),
        )
        .await?
        .body()
        .deserialize()
}

/// Sends the menu at `path` on `owner` the event that the entry `id` was clicked.
///
/// Errors as the call does.
pub(crate) async fn clicked(
    connection: &Connection,
    owner: &str,
    path: &str,
    id: MenuEntryId,
) -> zbus::Result<()> {
    connection
        .call_method(
            Some(owner),
            path,
            Some(MENU_INTERFACE),
            "Event",
            // libdbusmenu's clients send 0 as the data; applications ignore it
            &(id.0, "clicked", Variant::from(0_i32), NO_TIMESTAMP),
        )
        .await
        .map(drop)
}

/// The entries below `root`, depth first. Hidden entries are left out with their submenus.
fn entries(root: Node) -> Vec<MenuEntry> {
    let mut entries = Vec::new();
    let mut icon_budget = MAX_MENU_ICON_BYTES;
    add(
        MenuEntryId(root.id),
        root.children,
        0,
        &mut entries,
        &mut icon_budget,
    );
    entries
}

fn add(
    parent: MenuEntryId,
    children: Vec<Lenient<Node>>,
    depth: u32,
    entries: &mut Vec<MenuEntry>,
    icon_budget: &mut usize,
) {
    for Lenient(child) in children {
        if entries.len() >= MAX_MENU_ENTRIES {
            return;
        }
        let Some(Node {
            id,
            properties,
            children,
        }) = child
        else {
            continue;
        };
        if properties.visible == Some(false) {
            continue;
        }
        let has_submenu =
            properties.children_display.as_deref() == Some("submenu") || !children.is_empty();
        entries.push(entry(
            id,
            parent,
            depth,
            properties,
            has_submenu,
            icon_budget,
        ));
        add(
            MenuEntryId(id),
            children,
            depth.saturating_add(1),
            entries,
            icon_budget,
        );
    }
}

fn entry(
    id: i32,
    parent: MenuEntryId,
    depth: u32,
    properties: EntryProperties,
    has_submenu: bool,
    icon_budget: &mut usize,
) -> MenuEntry {
    let kind = match properties.kind.as_deref() {
        Some("separator") => MenuEntryKind::Separator,
        _ => MenuEntryKind::Standard,
    };
    let label = match kind {
        MenuEntryKind::Standard => bounded_line(
            strip_mnemonics(&properties.label.unwrap_or_default()),
            MAX_NAME_CHARS,
        ),
        MenuEntryKind::Separator => String::new(),
    };
    let name = properties.icon_name.unwrap_or_default();
    let pixels = properties
        .icon_data
        .as_deref()
        .and_then(|data| decode_png(data, *icon_budget))
        .inspect(|pixels| *icon_budget = icon_budget.saturating_sub(pixels.rgba().len()));
    MenuEntry {
        id: MenuEntryId(id),
        parent,
        depth,
        kind,
        label,
        enabled: properties.enabled.unwrap_or(true),
        toggle: toggle(properties.toggle_type.as_deref(), properties.toggle_state),
        icon: (!name.is_empty() || pixels.is_some()).then_some(Icon { name, pixels }),
        has_submenu,
    }
}

fn toggle(kind: Option<&str>, state: Option<i32>) -> Toggle {
    let state = match state {
        Some(0) => ToggleState::Off,
        Some(1) => ToggleState::On,
        _ => ToggleState::Indeterminate,
    };
    match kind {
        Some("checkmark") => Toggle::Checkmark(state),
        Some("radio") => Toggle::Radio(state),
        _ => Toggle::None,
    }
}

/// The label without its mnemonics: an underscore marks the next character as the access key,
/// and two stand for one underscore.
fn strip_mnemonics(label: &str) -> String {
    let mut stripped = String::with_capacity(label.len());
    let mut characters = label.chars();
    while let Some(character) = characters.next() {
        if character == '_' {
            stripped.extend(characters.next());
        } else {
            stripped.push(character);
        }
    }
    stripped
}

/// Decodes `icon-data`, a PNG, into [`Pixels`] with the alpha premultiplied. `None` for data that
/// isn't a PNG, or that decodes to more than [`MAX_ICON_BYTES`] or `budget` bytes.
fn decode_png(data: &[u8], budget: usize) -> Option<Pixels> {
    let max_bytes = MAX_ICON_BYTES.min(budget);
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(data), png::Limits { bytes: max_bytes });
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    // checked before allocating: the size comes from the header, which may claim anything
    let size = reader
        .output_buffer_size()
        .filter(|&size| size <= max_bytes)?;
    let mut buffer = vec![0; size];
    let frame = reader.next_frame(&mut buffer).ok()?;
    let output = buffer.get(..frame.buffer_size())?;
    let rgba = match frame.color_type {
        png::ColorType::Rgba => output.to_vec(),
        png::ColorType::Rgb => expand(output, 3, |pixel| match *pixel {
            [red, green, blue] => [red, green, blue, u8::MAX],
            _ => [0; 4],
        }),
        png::ColorType::GrayscaleAlpha => expand(output, 2, |pixel| match *pixel {
            [gray, alpha] => [gray, gray, gray, alpha],
            _ => [0; 4],
        }),
        png::ColorType::Grayscale => expand(output, 1, |pixel| match *pixel {
            [gray] => [gray, gray, gray, u8::MAX],
            _ => [0; 4],
        }),
        png::ColorType::Indexed => return None,
    };
    Pixels::from_straight_alpha(frame.width, frame.height, rgba)
}

fn expand(decoded: &[u8], channels: usize, rgba: impl Fn(&[u8]) -> [u8; 4]) -> Vec<u8> {
    decoded.chunks_exact(channels).flat_map(rgba).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zbus::wire::serialized::Context;
    use zbus::wire::{LE, to_bytes};

    use super::*;

    type Layout = (
        i32,
        HashMap<&'static str, Variant<'static>>,
        Vec<Variant<'static>>,
    );

    fn node(
        id: i32,
        properties: Vec<(&'static str, Variant<'static>)>,
        children: Vec<Layout>,
    ) -> Layout {
        (
            id,
            properties.into_iter().collect(),
            children.into_iter().map(Variant::from).collect(),
        )
    }

    /// `root` through the D-Bus wire format, as `GetLayout` returns it.
    fn read(root: Layout) -> Vec<MenuEntry> {
        let (_revision, root): (u32, Node) = to_bytes(Context::new(LE, 0), &(7_u32, root))
            .unwrap()
            .deserialize()
            .unwrap()
            .0;
        entries(root)
    }

    fn png(width: u32, height: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        bytes
    }

    #[test]
    fn the_layout_becomes_entries_depth_first() {
        let entries = read(node(
            0,
            vec![("children-display", Variant::from("submenu"))],
            vec![
                node(1, vec![("label", Variant::from("_Open"))], vec![]),
                node(2, vec![("type", Variant::from("separator"))], vec![]),
                node(
                    3,
                    vec![("label", Variant::from("_More"))],
                    vec![node(
                        4,
                        vec![
                            ("label", Variant::from("Snake__case")),
                            ("toggle-type", Variant::from("checkmark")),
                            ("toggle-state", Variant::from(1_i32)),
                            ("enabled", Variant::from(false)),
                        ],
                        vec![],
                    )],
                ),
                node(
                    5,
                    vec![("visible", Variant::from(false))],
                    vec![node(6, vec![], vec![])],
                ),
                node(
                    7,
                    vec![
                        ("label", Variant::from("Lazy")),
                        ("children-display", Variant::from("submenu")),
                        ("icon-name", Variant::from("folder")),
                    ],
                    vec![],
                ),
            ],
        ));
        let summary: Vec<_> = entries
            .iter()
            .map(|entry| {
                (
                    entry.id.0,
                    entry.parent.0,
                    entry.depth,
                    entry.label.as_str(),
                    entry.has_submenu,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (1, 0, 0, "Open", false),
                (2, 0, 0, "", false),
                (3, 0, 0, "More", true),
                (4, 3, 1, "Snake_case", false),
                (7, 0, 0, "Lazy", true),
            ]
        );
        assert_eq!(entries[1].kind, MenuEntryKind::Separator);
        assert!(entries[0].enabled && !entries[3].enabled);
        assert_eq!(entries[3].toggle, Toggle::Checkmark(ToggleState::On));
        assert_eq!(entries[0].toggle, Toggle::None);
        assert_eq!(entries[4].icon.as_ref().unwrap().name, "folder");
    }

    #[test]
    fn mistyped_properties_and_children_are_skipped() {
        let entries = read(node(
            0,
            vec![],
            vec![node(
                1,
                vec![
                    ("label", Variant::from(3_i32)),
                    ("enabled", Variant::from("no")),
                    ("toggle-type", Variant::from("radio")),
                ],
                vec![],
            )],
        ));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "");
        assert!(entries[0].enabled);
        assert_eq!(entries[0].toggle, Toggle::Radio(ToggleState::Indeterminate));
    }

    #[test]
    fn mnemonics_are_stripped() {
        assert_eq!(strip_mnemonics("_File"), "File");
        assert_eq!(strip_mnemonics("Save _As…"), "Save As…");
        assert_eq!(strip_mnemonics("a__b"), "a_b");
        assert_eq!(strip_mnemonics("trailing_"), "trailing");
        assert_eq!(strip_mnemonics(""), "");
    }

    #[test]
    fn icon_data_is_decoded_from_png() {
        let rgba = [10, 20, 30, 255, 100, 200, 50, 128];
        let pixels = decode_png(&png(2, 1, png::ColorType::Rgba, &rgba), usize::MAX).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (2, 1));
        // the alpha is multiplied in
        assert_eq!(pixels.rgba(), [10, 20, 30, 255, 50, 100, 25, 128]);

        let gray = decode_png(&png(1, 1, png::ColorType::Grayscale, &[9]), usize::MAX).unwrap();
        assert_eq!(gray.rgba(), [9, 9, 9, 255]);
        let rgb = decode_png(&png(1, 1, png::ColorType::Rgb, &[1, 2, 3]), usize::MAX).unwrap();
        assert_eq!(rgb.rgba(), [1, 2, 3, 255]);

        assert!(decode_png(b"not a png", usize::MAX).is_none());
        let huge = png(4096, 4096, png::ColorType::Grayscale, &vec![0; 4096 * 4096]);
        assert!(decode_png(&huge, usize::MAX).is_none());
    }

    #[test]
    fn an_entry_with_icon_data_has_its_pixels() {
        let data = png(1, 1, png::ColorType::Rgba, &[1, 2, 3, 4]);
        let entries = read(node(
            0,
            vec![],
            vec![node(1, vec![("icon-data", Variant::from(data))], vec![])],
        ));
        let icon = entries[0].icon.as_ref().unwrap();
        assert_eq!(icon.name, "");
        assert_eq!(icon.pixels.as_ref().unwrap().rgba(), [0, 0, 0, 4]);
    }

    #[test]
    fn a_menu_is_bounded_in_entries_and_labels() {
        let children = (1..=10_000)
            .map(|id| {
                node(
                    id,
                    vec![(
                        "label",
                        Variant::from(format!("{}\u{202e}\nx", "l".repeat(5000))),
                    )],
                    vec![],
                )
            })
            .collect();
        let entries = read(node(0, vec![], children));
        assert_eq!(entries.len(), MAX_MENU_ENTRIES);
        assert!(
            entries
                .iter()
                .all(|entry| entry.label.chars().count() == MAX_NAME_CHARS
                    && !entry.label.contains(['\u{202e}', '\n']))
        );
    }

    #[test]
    fn the_icons_of_a_menu_are_bounded_in_total() {
        let data = png(256, 256, png::ColorType::Rgba, &vec![7; 256 * 256 * 4]);
        // twice the entry cap
        let children = (1..=600)
            .map(|id| node(id, vec![("icon-data", Variant::from(data.clone()))], vec![]))
            .collect();
        let entries = read(node(0, vec![], children));
        let pixel_bytes: usize = entries
            .iter()
            .filter_map(|entry| entry.icon.as_ref()?.pixels.as_ref())
            .map(|pixels| pixels.rgba().len())
            .sum();
        assert_eq!(entries.len(), MAX_MENU_ENTRIES);
        assert!(
            pixel_bytes > 0 && pixel_bytes <= 8 << 20,
            "{pixel_bytes} bytes of pixels"
        );

        let large = png(1024, 1024, png::ColorType::Rgba, &vec![0; 1024 * 1024 * 4]);
        assert!(decode_png(&large, usize::MAX).is_none());
    }
}
