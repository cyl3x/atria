use std::env;
use std::path::PathBuf;

/// Where the service reads and writes. Each part is explicit, so a test reads fixture
/// directories and never the machine's applications or state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Backends {
    /// The `applications` directories in order of precedence: the entry of an id in an earlier
    /// directory hides the later ones.
    pub applications: Vec<PathBuf>,
    /// The user's languages, most preferred first, as `de_DE` or `sr_RS@latin`: the names are
    /// taken in the first of them an entry has, then its language alone (`de`).
    pub locales: Vec<String>,
    /// The current desktops that `OnlyShowIn` and `NotShowIn` are compared with.
    pub desktops: Vec<String>,
    /// The directories of `PATH`, where a `TryExec` is looked for.
    pub path: Vec<PathBuf>,
    /// The terminal a `Terminal=true` application runs in, a command that takes `-e` and the
    /// command to run. Without one, `xdg-terminal-exec` when it is in `path`, else the first of
    /// foot, alacritty, kitty, ghostty, wezterm, konsole, gnome-terminal and xterm that is.
    pub terminal: Option<String>,
    /// The file the launch counts are kept in; without one they aren't kept.
    pub state_file: Option<PathBuf>,
    /// The file the starts of a config's own items (`LaunchSearch.record-launch`) are kept in;
    /// without one they aren't kept.
    pub launches_file: Option<PathBuf>,
}

impl Backends {
    /// The machine's own, from the environment as the specifications say:
    ///
    /// - the directories are `$XDG_DATA_HOME/applications` (default `~/.local/share`), then
    ///   `applications` of each of `$XDG_DATA_DIRS` (default `/usr/local/share:/usr/share`);
    /// - the locale is the first of `$LC_ALL`, `$LC_MESSAGES` and `$LANG` that is set (`C` and
    ///   `POSIX` are none);
    /// - the desktops are `$XDG_CURRENT_DESKTOP`, split at `:`;
    /// - the terminal is `$TERMINAL`, if set;
    /// - the counts are in `$XDG_STATE_HOME/atria/applications.json` (default `~/.local/state`),
    ///   those of a config's own items in `launches.json` beside it.
    pub fn system() -> Self {
        let home = env::var_os("HOME").map(PathBuf::from);
        let directory = |variable: &str, default: &str| {
            env::var_os(variable)
                .map(PathBuf::from)
                .filter(|directory| directory.is_absolute())
                .or_else(|| home.as_ref().map(|home| home.join(default)))
        };
        let state = directory("XDG_STATE_HOME", ".local/state").map(|state| state.join("atria"));
        let data_dirs = env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|dirs| !dirs.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
        let applications = directory("XDG_DATA_HOME", ".local/share")
            .into_iter()
            .chain(env::split_paths(&data_dirs))
            .map(|directory| directory.join("applications"))
            .collect();
        Self {
            applications,
            locales: ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .filter_map(|variable| env::var(variable).ok())
                .find(|value| !value.is_empty())
                .and_then(|value| locale(&value))
                .into_iter()
                .collect(),
            desktops: env::var("XDG_CURRENT_DESKTOP")
                .unwrap_or_default()
                .split(':')
                .filter(|desktop| !desktop.is_empty())
                .map(str::to_owned)
                .collect(),
            path: env::var_os("PATH")
                .map(|path| env::split_paths(&path).collect())
                .unwrap_or_default(),
            terminal: env::var("TERMINAL")
                .ok()
                .filter(|terminal| !terminal.trim().is_empty()),
            state_file: state.as_ref().map(|state| state.join("applications.json")),
            launches_file: state.map(|state| state.join("launches.json")),
        }
    }
}

/// A locale as an entry's keys name it: without the encoding, `de_DE.UTF-8@euro` is
/// `de_DE@euro`. `None` for `C` and `POSIX`, which have no translations.
fn locale(value: &str) -> Option<String> {
    let (rest, modifier) = match value.split_once('@') {
        Some((rest, modifier)) => (rest, Some(modifier)),
        None => (value, None),
    };
    let language = rest
        .split_once('.')
        .map_or(rest, |(language, _encoding)| language);
    if matches!(language, "C" | "POSIX" | "") {
        return None;
    }
    Some(match modifier {
        Some(modifier) => format!("{language}@{modifier}"),
        None => language.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::locale;

    #[test]
    fn a_locale_loses_its_encoding_and_keeps_its_modifier() {
        assert_eq!(locale("de_DE.UTF-8").as_deref(), Some("de_DE"));
        assert_eq!(locale("sr_RS.UTF-8@latin").as_deref(), Some("sr_RS@latin"));
        assert_eq!(locale("fr").as_deref(), Some("fr"));
        assert_eq!(locale("C"), None);
        assert_eq!(locale("C.UTF-8"), None);
        assert_eq!(locale("POSIX"), None);
    }
}
