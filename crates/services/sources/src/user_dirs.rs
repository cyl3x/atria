//! The XDG user directories: `user-dirs.dirs` read into the six the library names, with the
//! English names of `xdg-user-dirs` where the file has no usable line.

use atria_core::definition::Shape;

/// The user's well-known directories, as absolute paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
#[shape(name = "SourceUserDirs")]
pub struct UserDirs {
    /// The desktop folder, `~/Desktop` unless the user chose another.
    pub desktop: String,
    /// The documents folder, `~/Documents` unless the user chose another.
    pub documents: String,
    /// The downloads folder, `~/Downloads` unless the user chose another.
    pub downloads: String,
    /// The music folder, `~/Music` unless the user chose another.
    pub music: String,
    /// The pictures folder, `~/Pictures` unless the user chose another.
    pub pictures: String,
    /// The videos folder, `~/Videos` unless the user chose another.
    pub videos: String,
}

/// Where the file is: `$XDG_CONFIG_HOME/user-dirs.dirs`, `~/.config` by default.
pub(crate) fn file_in(home: &str, config_home: Option<&str>) -> std::path::PathBuf {
    let config = match config_home {
        Some(config) if config.starts_with('/') => std::path::PathBuf::from(config),
        _ => std::path::Path::new(home).join(".config"),
    };
    config.join("user-dirs.dirs")
}

/// The directories `text` (the file's contents) names, under `home`. A line that is missing,
/// isn't `XDG_<NAME>_DIR="…"`, uses a variable other than `$HOME`, isn't absolute or is `$HOME`
/// alone (what `xdg-user-dirs` writes for a folder the user turned off) takes the default.
pub(crate) fn parse(text: &str, home: &str) -> UserDirs {
    if !home.starts_with('/') {
        return UserDirs::default();
    }
    let find = |name: &str, default: &str| {
        text.lines()
            .rev()
            .find_map(|line| value(line, name, home))
            .unwrap_or_else(|| format!("{}/{default}", home.trim_end_matches('/')))
    };
    UserDirs {
        desktop: find("DESKTOP", "Desktop"),
        documents: find("DOCUMENTS", "Documents"),
        downloads: find("DOWNLOAD", "Downloads"),
        music: find("MUSIC", "Music"),
        pictures: find("PICTURES", "Pictures"),
        videos: find("VIDEOS", "Videos"),
    }
}

/// The path `line` sets `XDG_<name>_DIR` to, expanded; `None` when it doesn't or can't be used.
fn value(line: &str, name: &str, home: &str) -> Option<String> {
    let rest = line
        .trim_start()
        .strip_prefix("XDG_")?
        .strip_prefix(name)?
        .strip_prefix("_DIR")?
        .trim_start()
        .strip_prefix('=')?;
    let quoted = rest.trim().strip_prefix('"')?;
    let mut path = String::new();
    let mut chars = quoted.chars();
    loop {
        match chars.next()? {
            '"' => break,
            '\\' => path.push(chars.next()?),
            character => path.push(character),
        }
    }
    let path = match path.strip_prefix("$HOME") {
        Some(below) if below.is_empty() || below.starts_with('/') => format!("{home}{below}"),
        _ => path,
    };
    let path = path.trim_end_matches('/');
    let home = home.trim_end_matches('/');
    (path.starts_with('/') && !path.contains('$') && path != home).then(|| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# comment\n\
        XDG_DESKTOP_DIR=\"$HOME/Schreibtisch\"\n\
        XDG_DOWNLOAD_DIR=\"$HOME/Downloads\"\n\
        XDG_MUSIC_DIR=\"$HOME\"\n\
        XDG_PICTURES_DIR=\"/data/Bilder\"\n\
        XDG_VIDEOS_DIR=\"$OTHER/Videos\"\n";

    #[test]
    fn the_lines_of_the_file_name_the_directories_under_home() {
        let dirs = parse(FILE, "/home/ann");
        assert_eq!(dirs.desktop, "/home/ann/Schreibtisch");
        assert_eq!(dirs.downloads, "/home/ann/Downloads");
        assert_eq!(dirs.pictures, "/data/Bilder");
    }

    #[test]
    fn a_missing_odd_or_home_alone_line_takes_the_english_name() {
        let dirs = parse(FILE, "/home/ann");
        assert_eq!(dirs.documents, "/home/ann/Documents", "no line");
        assert_eq!(dirs.music, "/home/ann/Music", "$HOME alone is not set");
        assert_eq!(dirs.videos, "/home/ann/Videos", "another variable");
        assert_eq!(parse("", "/home/ann/").pictures, "/home/ann/Pictures");
        assert_eq!(parse(FILE, ""), UserDirs::default(), "no home, no paths");
        let odd = "XDG_PICTURES_DIR=\"relative\"\nXDG_MUSIC_DIR=\"$HOMELESS\"\nXDG_VIDEOS_DIR=\"/x\nXDG_DESKTOP_DIR=/y\n";
        let dirs = parse(odd, "/home/ann");
        assert_eq!(
            [&dirs.pictures, &dirs.music, &dirs.videos, &dirs.desktop],
            [
                "/home/ann/Pictures",
                "/home/ann/Music",
                "/home/ann/Videos",
                "/home/ann/Desktop"
            ]
        );
    }

    #[test]
    fn the_file_is_in_the_config_home() {
        assert_eq!(
            file_in("/home/ann", None).to_str(),
            Some("/home/ann/.config/user-dirs.dirs")
        );
        assert_eq!(
            file_in("/home/ann", Some("/cfg")).to_str(),
            Some("/cfg/user-dirs.dirs")
        );
        assert_eq!(
            file_in("/home/ann", Some("rel")).to_str(),
            Some("/home/ann/.config/user-dirs.dirs")
        );
    }
}
