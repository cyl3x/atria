//! The xkb registry (xkeyboard-config's `rules/evdev.xml`): which layout and variant a
//! description such as `German (no dead keys)` belongs to, and the other way round. It owns
//! reading that one file; which keyboard speaks for the session is the backends' business.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::OnceCell;

use crate::KeyboardLayout;

/// The registry's root fixed at build time. Nix has no FHS path for xkeyboard-config, so the
/// package compiles its store path in, as libxkbcommon bakes in its own root.
const BUILT_IN_ROOT: Option<&str> = option_env!("ATRIA_XKB_CONFIG_ROOT");

/// The layouts and variants xkb knows, with their descriptions.
///
/// Empty (and every lookup a miss) where no registry is installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registry {
    /// Id to description.
    names: HashMap<String, String>,
    /// Description to id: the first layout, else the first variant, that has it.
    ids: HashMap<String, String>,
}

impl Registry {
    /// Reads the registry from every one of `$XKB_CONFIG_ROOT`, the root fixed at build time
    /// (`ATRIA_XKB_CONFIG_ROOT`), `/etc/xkb`, `/etc/X11/xkb`, the `X11/xkb` of every
    /// `$XDG_DATA_DIRS` entry, `/run/current-system/sw/share/X11/xkb` and `/usr/share/X11/xkb`:
    /// each root's `rules/evdev.xml` and `rules/evdev.extras.xml`, the earlier root's entry
    /// winning. Blocks on file I/O: run it off the services runtime. Empty when there is none or
    /// it can't be read.
    #[must_use]
    pub fn load() -> Self {
        Self::load_from(&candidates())
    }

    /// The registry in `cell`, read off the services runtime ([`load`](Self::load)) by the first
    /// call and shared by the later ones: a service keeps one cell across its restarts.
    pub async fn shared(cell: &OnceCell<Arc<Self>>) -> Arc<Self> {
        Arc::clone(
            cell.get_or_init(|| async {
                Arc::new(
                    atria_core::spawn_blocking(Self::load)
                        .await
                        .unwrap_or_default(),
                )
            })
            .await,
        )
    }

    /// The registry the files of `roots` describe, as [`load`](Self::load) reads them.
    #[must_use]
    pub fn load_from(roots: &[PathBuf]) -> Self {
        let mut registry = Self::default();
        for root in roots {
            for file in ["rules/evdev.xml", "rules/evdev.extras.xml"] {
                if let Ok(text) = std::fs::read_to_string(root.join(file)) {
                    registry.extend(Self::parse(&text));
                }
            }
        }
        registry
    }

    /// Adds what `other` knows and `self` doesn't.
    fn extend(&mut self, other: Self) {
        for (description, id) in other.ids {
            self.ids.entry(description).or_insert(id);
        }
        for (id, description) in other.names {
            self.names.entry(id).or_insert(description);
        }
    }

    /// The registry `evdev_xml` describes. Anything it doesn't recognise is skipped.
    #[must_use]
    pub fn parse(evdev_xml: &str) -> Self {
        let mut layouts = Vec::new();
        let mut variants = Vec::new();
        let list = between(evdev_xml, "<layoutList>", "</layoutList>");
        for layout in list.split("<layout>").skip(1) {
            let (head, rest) = layout.split_once("<variantList>").unwrap_or((layout, ""));
            let Some((id, description)) = item(head) else {
                continue;
            };
            for variant in rest.split("<variant>").skip(1) {
                if let Some((name, description)) = item(variant) {
                    variants.push((format!("{id}({name})"), description));
                }
            }
            layouts.push((id, description));
        }
        let mut registry = Self::default();
        for (id, description) in layouts.into_iter().chain(variants) {
            registry
                .ids
                .entry(description.clone())
                .or_insert_with(|| id.clone());
            registry.names.entry(id).or_insert(description);
        }
        registry
    }

    /// The row for a layout `description` as xkb names it (what sway reports): its id when the
    /// registry knows the description, else the description itself, which keeps the id unique and
    /// not empty.
    #[must_use]
    pub fn from_description(&self, description: &str) -> KeyboardLayout {
        KeyboardLayout {
            id: self
                .ids
                .get(description)
                .map_or(description, String::as_str)
                .to_owned(),
            name: description.to_owned(),
        }
    }

    /// The row for the xkb layout `id` (`de`, `us(intl)`): the registry's description as its
    /// name, else the id itself.
    #[must_use]
    pub fn from_id(&self, id: &str) -> KeyboardLayout {
        KeyboardLayout {
            id: id.to_owned(),
            name: self.names.get(id).map_or(id, String::as_str).to_owned(),
        }
    }
}

fn candidates() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(root) = std::env::var_os("XKB_CONFIG_ROOT").filter(|root| !root.is_empty()) {
        roots.push(PathBuf::from(root));
    }
    roots.extend(BUILT_IN_ROOT.map(PathBuf::from));
    roots.push("/etc/xkb".into());
    roots.push("/etc/X11/xkb".into());
    if let Some(dirs) = std::env::var_os("XDG_DATA_DIRS") {
        roots.extend(std::env::split_paths(&dirs).map(|dir| dir.join("X11/xkb")));
    }
    roots.push("/run/current-system/sw/share/X11/xkb".into());
    roots.push("/usr/share/X11/xkb".into());
    roots.retain(|root| Path::new(root).is_absolute());
    roots
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let Some((_, rest)) = text.split_once(start) else {
        return "";
    };
    rest.split_once(end).map_or(rest, |(inside, _)| inside)
}

/// The `name` and `description` of the first `configItem` in `text`.
fn item(text: &str) -> Option<(String, String)> {
    Some((
        unescape(between(text, "<name>", "</name>")).filter(|name| !name.is_empty())?,
        unescape(between(text, "<description>", "</description>"))?,
    ))
}

fn unescape(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| {
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVDEV: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<xkbConfigRegistry version="1.1">
  <modelList><model><configItem><name>pc105</name><description>Generic 105-key PC</description></configItem></model></modelList>
  <layoutList>
    <layout>
      <configItem>
        <name>us</name>
        <!-- a comment -->
        <description>English (US)</description>
      </configItem>
      <variantList>
        <variant><configItem><name>intl</name><description>English (US, intl., with dead keys)</description></configItem></variant>
      </variantList>
    </layout>
    <layout>
      <configItem><name>de</name><description>German</description></configItem>
      <variantList>
        <variant><configItem><name>nodeadkeys</name><description>German (no dead keys)</description></configItem></variant>
        <variant><configItem><name>dup</name><description>English (US)</description></configItem></variant>
      </variantList>
    </layout>
    <layout>
      <configItem><name>fr</name><description>French &amp; more</description></configItem>
    </layout>
  </layoutList>
</xkbConfigRegistry>"#;

    fn row(id: &str, name: &str) -> KeyboardLayout {
        KeyboardLayout {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn a_description_maps_to_its_layout_or_variant() {
        let registry = Registry::parse(EVDEV);
        assert_eq!(registry.from_description("German"), row("de", "German"));
        assert_eq!(
            registry.from_description("German (no dead keys)"),
            row("de(nodeadkeys)", "German (no dead keys)")
        );
        assert_eq!(
            registry.from_description("English (US, intl., with dead keys)"),
            row("us(intl)", "English (US, intl., with dead keys)")
        );
        assert_eq!(
            registry.from_description("French & more"),
            row("fr", "French & more")
        );
    }

    #[test]
    fn a_layout_wins_over_a_variant_with_the_same_description() {
        let registry = Registry::parse(EVDEV);
        assert_eq!(registry.from_description("English (US)").id, "us");
    }

    #[test]
    fn an_unknown_description_is_its_own_id() {
        let registry = Registry::parse(EVDEV);
        assert_eq!(
            registry.from_description("Klingon"),
            row("Klingon", "Klingon")
        );
        assert_eq!(
            Registry::default().from_description("German"),
            row("German", "German")
        );
    }

    #[test]
    fn an_id_maps_to_its_description_or_is_its_own_name() {
        let registry = Registry::parse(EVDEV);
        assert_eq!(
            registry.from_id("de(nodeadkeys)"),
            row("de(nodeadkeys)", "German (no dead keys)")
        );
        assert_eq!(registry.from_id("us"), row("us", "English (US)"));
        assert_eq!(registry.from_id("xx"), row("xx", "xx"));
    }

    /// Against the registry of the root fixed at build time (the dev shell and the Nix build have
    /// one), never the machine's own files or `$XDG_DATA_DIRS`.
    #[test]
    fn the_build_time_registry_names_the_common_layouts() {
        let Some(root) = BUILT_IN_ROOT else {
            eprintln!("no xkb root fixed at build time: skipped");
            return;
        };
        let registry = Registry::load_from(&[PathBuf::from(root)]);
        if registry == Registry::default() {
            eprintln!("no xkb registry in the build-time root: skipped");
            return;
        }
        for (id, name) in [
            ("us", "English (US)"),
            ("de", "German"),
            ("de(nodeadkeys)", "German (no dead keys)"),
            ("us(intl)", "English (US, intl., with dead keys)"),
            ("fr", "French"),
            ("gb", "English (UK)"),
            ("ru", "Russian"),
            ("jp", "Japanese"),
        ] {
            assert_eq!(registry.from_id(id), row(id, name), "{id}");
            assert_eq!(registry.from_description(name), row(id, name), "{name}");
        }
    }

    #[test]
    fn a_variant_only_the_extras_file_lists_is_known() {
        let root = tempfile::tempdir().unwrap();
        let rules = root.path().join("rules");
        std::fs::create_dir(&rules).unwrap();
        std::fs::write(rules.join("evdev.xml"), EVDEV).unwrap();
        std::fs::write(
            rules.join("evdev.extras.xml"),
            r"<layoutList><layout><configItem><name>de</name><description>German</description></configItem>
               <variantList><variant><configItem><name>bone</name><description>German (Bone)</description></configItem></variant></variantList>
               </layout></layoutList>",
        )
        .unwrap();
        let registry = Registry::load_from(&[root.path().to_owned()]);
        assert_eq!(
            registry.from_description("German (Bone)"),
            row("de(bone)", "German (Bone)")
        );
        assert_eq!(registry.from_id("de(bone)").name, "German (Bone)");
        assert_eq!(registry.from_id("us").name, "English (US)");
    }

    #[test]
    fn a_partial_root_doesnt_hide_the_complete_one_after_it() {
        let partial = tempfile::tempdir().unwrap();
        let full = tempfile::tempdir().unwrap();
        for (root, text) in [
            (
                &partial,
                r"<layoutList><layout><configItem><name>xx</name><description>Custom</description></configItem></layout></layoutList>",
            ),
            (&full, EVDEV),
        ] {
            std::fs::create_dir(root.path().join("rules")).unwrap();
            std::fs::write(root.path().join("rules/evdev.xml"), text).unwrap();
        }
        let registry = Registry::load_from(&[partial.path().to_owned(), full.path().to_owned()]);
        assert_eq!(registry.from_id("xx").name, "Custom");
        assert_eq!(registry.from_id("de").name, "German");
    }
}
