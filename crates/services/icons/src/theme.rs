//! The icon theme names are looked up in when a config names none: GTK's, read once.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The theme `hicolor`, which every theme falls back to and the lookup needs to exist.
const FALLBACK: &str = "hicolor";

/// Where the default icon theme comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Theme {
    /// GTK's: `gsettings` (`org.gnome.desktop.interface icon-theme`), else `gtk-icon-theme-name`
    /// in `gtk-3.0/settings.ini` of `config_home`, else `hicolor`.
    Gtk {
        /// `$XDG_CONFIG_HOME`, or `~/.config`; `None` reads no file.
        config_home: Option<PathBuf>,
    },
    /// This theme, whatever the desktop says.
    Named(String),
}

/// The default theme's name, found by the first lookup that needs it and kept.
#[derive(Debug)]
pub(crate) struct Themes {
    source: Theme,
    name: OnceLock<String>,
}

impl Themes {
    pub(crate) fn new(source: Theme) -> Self {
        Self {
            source,
            name: OnceLock::new(),
        }
    }

    /// The name of the default theme. Blocking the first time: it may run `gsettings` and read a
    /// file.
    pub(crate) fn name(&self) -> &str {
        self.name.get_or_init(|| match &self.source {
            Theme::Named(name) => usable(name).unwrap_or_else(|| FALLBACK.to_owned()),
            Theme::Gtk { config_home } => {
                let settings = config_home.as_ref().and_then(|home| {
                    fs::read_to_string(home.join("gtk-3.0").join("settings.ini")).ok()
                });
                gtk_theme_from(gsettings().as_deref(), settings.as_deref())
            }
        })
    }
}

/// `name` when it can be a theme's directory name.
fn usable(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && !name.contains(['/', '\0'])).then(|| name.to_owned())
}

/// What `gsettings get org.gnome.desktop.interface icon-theme` prints, without the quotes.
fn gsettings() -> Option<String> {
    let output = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The theme from the answer of gsettings, else from the text of `settings.ini`, else
/// `hicolor`. Both give the theme's directory name, which the lookup takes as it is.
pub(crate) fn gtk_theme_from(gsettings: Option<&str>, settings_ini: Option<&str>) -> String {
    let from_gsettings = gsettings.and_then(|text| usable(text.trim().trim_matches('\'')));
    let from_ini = || {
        settings_ini?.lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "gtk-icon-theme-name")
                .then(|| usable(value))
                .flatten()
        })
    };
    from_gsettings
        .or_else(from_ini)
        .unwrap_or_else(|| FALLBACK.to_owned())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn the_directory_name_of_gsettings_is_used_as_it_is() {
        assert_eq!(gtk_theme_from(Some("'breeze-dark'\n"), None), "breeze-dark");
        assert_eq!(
            gtk_theme_from(
                Some("''\n"),
                Some("[Settings]\ngtk-icon-theme-name = Papirus\n")
            ),
            "Papirus"
        );
        assert_eq!(
            gtk_theme_from(None, Some("gtk-theme-name=x\ngtk-icon-theme-name=breeze\n")),
            "breeze"
        );
        assert_eq!(gtk_theme_from(None, None), "hicolor");
        assert_eq!(gtk_theme_from(Some("'../x'"), None), "hicolor");
    }

    #[test]
    fn a_named_theme_is_kept_and_a_bad_one_is_hicolor() {
        assert_eq!(
            Themes::new(Theme::Named("Papirus".into())).name(),
            "Papirus"
        );
        assert_eq!(Themes::new(Theme::Named("a/b".into())).name(), "hicolor");
    }

    #[test]
    fn the_name_is_resolved_once() {
        let themes = Themes::new(Theme::Named("x".into()));
        let counted = Cell::new(0);
        let first = themes.name.get_or_init(|| {
            counted.set(counted.get() + 1);
            "first".to_owned()
        });
        let again = themes.name.get_or_init(|| {
            counted.set(counted.get() + 1);
            "second".to_owned()
        });
        assert_eq!(
            (first.as_str(), again.as_str(), counted.get()),
            ("first", "first", 1)
        );
        assert_eq!(themes.name(), "first");
    }
}
