//! The real programs the stories open, nothing dressed up as another: the window each starts in,
//! the configuration it starts with, and mpd with its MPRIS bridge, which plays generated tracks
//! as the session's music player.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use atria_headless::Session;

/// The album the generated tracks belong to, as the scenario's player had it.
const ALBUM: &str = "Test Patterns";
const ARTIST: &str = "The Placeholders";
/// Title, length in seconds and the pitch of the sine each track is made of.
const TRACKS: [(&str, u32, u32); 3] = [
    ("Morning Light", 214, 220),
    ("Headless Highway", 187, 262),
    ("Idle Wakeups", 243, 330),
];

/// The command line of the window a flow's `windows` list names, or `None` for a name the tool
/// does not know. Programs that run in a terminal get a foot window whose app id is the program's.
pub(crate) fn window_words(name: &str, work: &Path, home: &Path) -> Option<Vec<String>> {
    let rc = work.join("bashrc");
    let picture = home.join("Pictures/wallpaper.png");
    let terminal = |app_id: &str, title: &str, command: &[&str]| {
        let mut words: Vec<String> = ["foot", "-D"].map(str::to_owned).to_vec();
        words.push(home.join("demo").to_string_lossy().into_owned());
        words.push("-c".to_owned());
        words.push(work.join("foot.ini").to_string_lossy().into_owned());
        words.extend(["--app-id", app_id, "--title", title, "-e"].map(str::to_owned));
        words.extend(command.iter().map(|word| (*word).to_owned()));
        words
    };
    Some(match name {
        "foot" => terminal(
            "foot",
            "~/demo",
            &["bash", "--rcfile", &rc.to_string_lossy()],
        ),
        "editor" => terminal("micro", "notes.txt", &["micro", "notes.txt"]),
        "files" => terminal("yazi", "Files", &["yazi"]),
        "music" => terminal("ncmpcpp", "Music", &["ncmpcpp"]),
        "viewer" => vec!["eog".to_owned(), picture.to_string_lossy().into_owned()],
        _ => return None,
    })
}

/// Writes the settings the programs read from the config directories: the terminal's look, micro's
/// colour scheme, where ncmpcpp finds mpd, eog's layout (`GSettings`' keyfile backend, which the
/// environment selects) and the icon theme GTK 4 programs use.
pub(crate) fn configure(
    config_homes: &[PathBuf],
    work: &Path,
    icon_theme: Option<&str>,
) -> Result<(), String> {
    for home in config_homes {
        let put = |path: &str, text: String| {
            let file = home.join(path);
            if let Some(dir) = file.parent() {
                fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
            }
            fs::write(&file, text).map_err(|error| format!("{}: {error}", file.display()))
        };
        // the terminal the launcher picks for a `Terminal=true` entry reads its settings here
        let foot = fs::read_to_string(work.join("foot.ini")).unwrap_or_default();
        put("foot/foot.ini", foot)?;
        put(
            "micro/settings.json",
            "{\"colorscheme\": \"simple\"}\n".to_owned(),
        )?;
        put(
            "ncmpcpp/config",
            format!("mpd_host = {MPD_HOST}\nmpd_port = {MPD_PORT}\n"),
        )?;
        // eog opens without its sidebar and gallery, which would crowd a small window
        put(
            "glib-2.0/settings/keyfile",
            "[org/gnome/eog/ui]\nsidebar=false\nimage-gallery=false\n".to_owned(),
        )?;
        if let Some(theme) = icon_theme {
            put(
                "gtk-4.0/settings.ini",
                format!("[Settings]\ngtk-icon-theme-name={theme}\n"),
            )?;
        }
    }
    Ok(())
}

/// Where mpd listens: the name ncmpcpp shows.
const MPD_HOST: &str = "localhost";
const MPD_PORT: u16 = 6600;

/// A one-page PDF with a line of text, for the preview of a file manager.
pub(crate) fn pdf(text: &str) -> Vec<u8> {
    let stream = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (number, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        write!(out, "{} 0 obj\n{object}\nendobj\n", number + 1).unwrap_or_default();
    }
    let xref = out.len();
    let count = objects.len() + 1;
    write!(out, "xref\n0 {count}\n0000000000 65535 f \n").unwrap_or_default();
    for offset in offsets {
        writeln!(out, "{offset:010} 00000 n ").unwrap_or_default();
    }
    write!(
        out,
        "trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    )
    .unwrap_or_default();
    out.into_bytes()
}

/// Makes the tracks of the album: sines of different pitch, tagged, with the cover embedded.
pub(crate) fn make_tracks(work: &Path, cover: &Path) -> Result<(), String> {
    let dir = work.join("mpd/music");
    fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    for (number, (title, seconds, pitch)) in TRACKS.iter().enumerate() {
        let file = dir.join(format!("{:02} {title}.mp3", number + 1));
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!(
                "sine=frequency={pitch}:sample_rate=22050:duration={seconds}"
            ))
            .arg("-i")
            .arg(cover)
            .args([
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:a",
                "libmp3lame",
                "-q:a",
                "9",
            ])
            .args([
                "-c:v",
                "mjpeg",
                "-vf",
                "scale=300:300",
                "-id3v2_version",
                "3",
            ])
            .args(["-metadata:s:v", "title=Album cover"])
            .args(["-metadata:s:v", "comment=Cover (front)"])
            .arg("-metadata")
            .arg(format!("title={title}"))
            .arg("-metadata")
            .arg(format!("artist={ARTIST}"))
            .arg("-metadata")
            .arg(format!("album={ALBUM}"))
            .arg("-metadata")
            .arg(format!("track={}", number + 1))
            .arg(&file)
            .stdin(Stdio::null())
            .status()
            .map_err(|error| format!("ffmpeg: {error}"))?;
        status
            .success()
            .then_some(())
            .ok_or_else(|| format!("ffmpeg made no {}: {status}", file.display()))?;
    }
    Ok(())
}

/// Sends commands to mpd and waits for its `OK`.
fn ask(commands: &[&str]) -> Result<Vec<String>, String> {
    let stream =
        TcpStream::connect((MPD_HOST, MPD_PORT)).map_err(|error| format!("mpd: {error}"))?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
    let mut writer = stream;
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    let mut lines = Vec::new();
    for command in commands {
        writeln!(writer, "{command}").map_err(|error| format!("mpd: {error}"))?;
        loop {
            line.clear();
            reader
                .read_line(&mut line)
                .map_err(|error| format!("mpd: {error}"))?;
            let text = line.trim_end().to_owned();
            if text == "OK" {
                break;
            }
            if text.starts_with("ACK") || text.is_empty() {
                return Err(format!("mpd refused {command:?}: {text}"));
            }
            lines.push(text);
        }
    }
    Ok(lines)
}

/// mpd and the bridge that makes it an MPRIS player, children that end with the session.
pub(crate) struct Music {
    children: Vec<Child>,
}

impl Drop for Music {
    fn drop(&mut self) {
        for child in &mut self.children {
            drop(child.kill());
            drop(child.wait());
        }
    }
}

impl Music {
    /// Starts mpd on a null output with the album queued and the second track playing, then the
    /// bridge on the session's bus.
    pub(crate) fn start(session: &Session, work: &Path) -> Result<Self, String> {
        let dir = work.join("mpd");
        for sub in ["playlists", "music"] {
            fs::create_dir_all(dir.join(sub))
                .map_err(|error| format!("{}: {error}", dir.display()))?;
        }
        let conf = dir.join("mpd.conf");
        fs::write(
            &conf,
            format!(
                "music_directory \"{d}/music\"\nplaylist_directory \"{d}/playlists\"\ndb_file \"{d}/db\"\nstate_file \"{d}/state\"\nbind_to_address \"{MPD_HOST}\"\nport \"{MPD_PORT}\"\naudio_output {{\n  type \"null\"\n  name \"Null\"\n  mixer_type \"software\"\n}}\n",
                d = dir.display()
            ),
        )
        .map_err(|error| format!("{}: {error}", conf.display()))?;
        let spawn = |program: &str, args: &[&str]| -> Result<Child, String> {
            session
                .command(program)
                .map_err(|error| error.to_string())?
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|error| format!("{program}: {error}"))
        };
        let mut music = Self {
            children: vec![spawn("mpd", &["--no-daemon", &conf.to_string_lossy()])?],
        };
        let until = Instant::now() + Duration::from_secs(20);
        while ask(&["ping"]).is_err() {
            if Instant::now() > until {
                return Err("mpd did not answer within 20 s".to_owned());
            }
            crate::pause(Duration::from_millis(100));
        }
        ask(&["update"])?;
        while ask(&["status"])?
            .iter()
            .any(|line| line.starts_with("updating_db"))
        {
            if Instant::now() > until {
                return Err("mpd did not index the tracks within 20 s".to_owned());
            }
            crate::pause(Duration::from_millis(100));
        }
        // the first index may not have the tracks yet
        loop {
            ask(&["clear", "add \"\""])?;
            if ask(&["status"])?
                .iter()
                .any(|line| line.starts_with("playlistlength: ") && line != "playlistlength: 0")
            {
                break;
            }
            if Instant::now() > until {
                return Err("mpd has no tracks to queue".to_owned());
            }
            crate::pause(Duration::from_millis(200));
        }
        ask(&["repeat 1", "setvol 80", "play 1", "seekcur 42"])?;
        music.children.push(spawn(
            "mpd-mpris",
            &[
                "-no-instance",
                "-host",
                MPD_HOST,
                "-port",
                &MPD_PORT.to_string(),
            ],
        )?);
        Ok(music)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_lists_its_table_where_it_says() {
        let text = String::from_utf8(pdf("Invoice")).expect("text");
        let says: usize = text
            .lines()
            .skip_while(|line| *line != "startxref")
            .nth(1)
            .expect("an offset")
            .parse()
            .expect("a number");
        assert!(
            text.as_bytes()
                .get(says..)
                .expect("inside")
                .starts_with(b"xref\n")
        );
        assert!(text.contains("(Invoice) Tj"));
    }

    #[test]
    fn a_program_in_a_terminal_gets_a_window_with_its_own_app_id() {
        let words =
            |name| window_words(name, Path::new("/w"), Path::new("/h")).expect("a known window");
        let editor = words("editor");
        assert_eq!(editor[0], "foot");
        assert!(editor.windows(2).any(|pair| pair == ["--app-id", "micro"]));
        assert_eq!(editor.last().map(String::as_str), Some("notes.txt"));
        assert_eq!(words("viewer")[0], "eog");
        assert!(window_words("firefox", Path::new("/w"), Path::new("/h")).is_none());
    }
}
