//! MPRIS on the bus, as far as the service reads it: which bus names are players, and their
//! properties, as the mirror holds them, into plain data. Leniently: players get types wrong
//! (Spotify sends `mpris:trackid` as a string and `mpris:length` unsigned, some send
//! `xesam:artist` as one string or nest values in another variant), and a property that doesn't
//! fit takes its default rather than hiding the player. Pure, so it's tested without a bus.

use std::time::Duration;

use atria_core::{MAX_LIST_ITEMS, MAX_NAME_CHARS, MAX_TEXT_CHARS, bounded_line};
use atria_dbus::Props;
use percent_encoding::percent_decode_str;
use zbus::{OwnedVariant, Variant};

use crate::state::{LoopStatus, PlaybackStatus, Player, PlayerName, Track, TrackId};

/// The player's object, the same on every player.
pub(crate) const PATH: &str = "/org/mpris/MediaPlayer2";
/// The root interface: identity and raising the window.
pub(crate) const ROOT: &str = "org.mpris.MediaPlayer2";
/// The player interface: playback, the track, and the position.
pub(crate) const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// The most bytes of a reply or signal body the mirror takes from a player, an app. Containers are
/// stepped over, so a kept string costs only its own size; the cap leaves room for metadata with
/// an inline picture (a base64 `artUrl`).
pub(crate) const MAX_BODY_BYTES: usize = 8 << 20;
/// What the service reads of the root interface; the mirror steps over the rest on the wire.
pub(crate) const ROOT_PROPERTIES: &[&str] = &["Identity", "DesktopEntry", "CanRaise"];
/// What the service reads of the player interface.
pub(crate) const PLAYER_PROPERTIES: &[&str] = &[
    "PlaybackStatus",
    "LoopStatus",
    "Shuffle",
    "Volume",
    "Rate",
    "CanControl",
    "CanPlay",
    "CanPause",
    "CanGoNext",
    "CanGoPrevious",
    "CanSeek",
    "Metadata",
    "Position",
];
/// The entries of `Metadata` that [`track`] reads: players put whole lyrics and pictures into the
/// others.
pub(crate) const METADATA_KEYS: &[&str] = &[
    "mpris:trackid",
    "mpris:length",
    "mpris:artUrl",
    "xesam:title",
    "xesam:artist",
    "xesam:album",
    "xesam:url",
];
const PREFIX: &str = "org.mpris.MediaPlayer2.";
/// playerctld's mirror of the other players: a second copy of one of them, never a player.
const PLAYERCTLD: &str = "playerctld";
/// The track id that means no track.
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

/// The application part of a player's bus name: without `org.mpris.MediaPlayer2.` and an
/// instance suffix (`.instance7389` as the specification suggests, `.instance_1_23` as Firefox
/// does). `None` when `name` isn't a player's, or is playerctld's mirror.
pub(crate) fn app_of(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(PREFIX)?;
    let app = rest
        .split_once(".instance")
        .map_or(rest, |(app, _instance)| app);
    (!app.is_empty() && app != PLAYERCTLD).then_some(app)
}

/// A player that hasn't been read yet.
pub(crate) fn unread(name: PlayerName, app: &str) -> Player {
    Player {
        name,
        app: app.to_owned(),
        rate: 1.0,
        ..Player::default()
    }
}

/// Writes the root interface's properties into `player`. Reads are absolute: what `props` lacks
/// takes its default.
pub(crate) fn apply_root(props: &Props, player: &mut Player) {
    player.identity = text_of(props, "Identity");
    player.desktop_entry = text_of(props, "DesktopEntry");
    player.can.raise = flag(props, "CanRaise");
}

/// Writes the player interface's properties into `player`, but for its position, which no signal
/// announces (see [`position`]). Reads are absolute: what `props` lacks takes its default.
pub(crate) fn apply_player(props: &Props, player: &mut Player) {
    let get = |key: &str| props.get::<OwnedVariant>(key);
    player.status = match get("PlaybackStatus").as_deref().and_then(text) {
        Some(status) if status.eq_ignore_ascii_case("playing") => PlaybackStatus::Playing,
        Some(status) if status.eq_ignore_ascii_case("paused") => PlaybackStatus::Paused,
        _ => PlaybackStatus::Stopped,
    };
    player.loop_status = match get("LoopStatus").as_deref().and_then(text) {
        Some(status) if status.eq_ignore_ascii_case("none") => Some(LoopStatus::Off),
        Some(status) if status.eq_ignore_ascii_case("track") => Some(LoopStatus::Track),
        Some(status) if status.eq_ignore_ascii_case("playlist") => Some(LoopStatus::Playlist),
        _ => None,
    };
    player.shuffle = get("Shuffle").as_deref().and_then(boolean);
    player.volume = get("Volume")
        .as_deref()
        .and_then(double)
        .filter(|volume| volume.is_finite())
        .map(|volume| volume.max(0.0));
    // 0 isn't a rate (the specification says to pause instead), and a position mustn't run back
    player.rate = get("Rate")
        .as_deref()
        .and_then(double)
        .filter(|rate| rate.is_finite() && *rate > 0.0)
        .unwrap_or(1.0);
    player.can.control = flag(props, "CanControl");
    player.can.play = flag(props, "CanPlay");
    player.can.pause = flag(props, "CanPause");
    player.can.next = flag(props, "CanGoNext");
    player.can.previous = flag(props, "CanGoPrevious");
    player.can.seek = flag(props, "CanSeek");
    player.track = get("Metadata").as_deref().map(track).unwrap_or_default();
}

/// Where in the track the player says it is (`Position`); `None` when it doesn't say. The service
/// keeps the position apart from the properties: no signal announces it as it moves.
pub(crate) fn position(props: &Props) -> Option<Duration> {
    props
        .get::<OwnedVariant>("Position")
        .as_deref()
        .and_then(micros)
        .map(duration)
}

/// The position a `Properties.Get` of `Position` answered, as [`position`] reads it.
pub(crate) fn position_of(value: &Variant<'_>) -> Option<Duration> {
    micros(value).map(duration)
}

/// A track from `Metadata`, `a{sv}` by the specification. Anything else, such as a dictionary of
/// strings, is read as far as its entries fit.
pub(crate) fn track(metadata: &Variant<'_>) -> Track {
    let mut track = Track::default();
    let Variant::Dict(entries) = unwrapped(metadata) else {
        return track;
    };
    for (key, value) in entries.iter() {
        let Some(key) = text(key) else {
            continue;
        };
        match key.as_str() {
            "mpris:trackid" => {
                track.id = long_line(value)
                    .filter(|id| !id.is_empty() && id != NO_TRACK)
                    .map(TrackId);
            }
            "mpris:length" => {
                track.length = micros(value).filter(|&micros| micros > 0).map(duration);
            }
            "mpris:artUrl" => track.art_url = long_line(value).unwrap_or_default(),
            "xesam:title" => track.title = line(value),
            "xesam:artist" => track.artists = artists(value),
            "xesam:album" => track.album = line(value),
            "xesam:url" => track.url = long_line(value).unwrap_or_default(),
            _ => {}
        }
    }
    track
}

/// The art URL a player's track may show: a sandboxed player's `file://` URL or path is empty,
/// because the shell would open it with the user's rights and show a file the sandbox can't read.
/// Other URLs pass; the icon service doesn't fetch them.
pub(crate) fn art_for(art_url: String, sandboxed: bool) -> String {
    let url = art_url.trim_start();
    let is_file = url.starts_with('/')
        || url
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
    if sandboxed && is_file {
        String::new()
    } else {
        art_url
    }
}

/// The file a `file://` art URL names, as a plain path: the host empty or
/// `localhost`, no query or fragment, a percent-decoded absolute path without a NUL. Empty for
/// anything else and for a `sandboxed` player, whose files the shell may not be able to read as
/// the player can, nor the player as the shell can.
pub(crate) fn art_file_of(art_url: &str, sandboxed: bool) -> String {
    if sandboxed {
        return String::new();
    }
    let Some(rest) = art_url
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file://"))
        .and_then(|_| art_url.get(7..))
    else {
        return String::new();
    };
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') || path.contains(['?', '#']) {
        return String::new();
    }
    let Ok(decoded) = percent_decode_str(path).decode_utf8() else {
        return String::new();
    };
    if decoded.contains('\0') {
        return String::new();
    }
    decoded.into_owned()
}

/// `value` without the variants around it: some players wrap a value in one more variant.
fn unwrapped<'a>(mut value: &'a Variant<'a>) -> &'a Variant<'a> {
    while let Variant::Variant(inner) = value {
        value = inner;
    }
    value
}

/// A string or an object path as text.
fn str_of<'a>(value: &'a Variant<'a>) -> Option<&'a str> {
    match unwrapped(value) {
        Variant::Str(text) => Some(text.as_str()),
        Variant::ObjectPath(path) => Some(path.as_str()),
        _ => None,
    }
}

fn text(value: &Variant<'_>) -> Option<String> {
    str_of(value).map(str::to_owned)
}

/// An id or a URL as one line of at most [`MAX_TEXT_CHARS`], which a player chooses.
fn long_line(value: &Variant<'_>) -> Option<String> {
    str_of(value).map(|text| bounded_line(text, MAX_TEXT_CHARS))
}

/// A string as one bounded line: players choose their titles, and a long one would keep the UI
/// thread busy laying it out.
fn line(value: &Variant<'_>) -> String {
    bounded_line(str_of(value).unwrap_or_default(), MAX_NAME_CHARS)
}

/// The artists: a list of strings, or a single one, each a bounded line, without empty entries,
/// the first few only.
fn artists(value: &Variant<'_>) -> Vec<String> {
    let all: Box<dyn Iterator<Item = &str> + '_> = match unwrapped(value) {
        Variant::Array(items) => Box::new(items.inner().iter().filter_map(str_of)),
        single => Box::new(str_of(single).into_iter()),
    };
    all.map(|artist| bounded_line(artist, MAX_NAME_CHARS))
        .filter(|artist| !artist.is_empty())
        .take(MAX_LIST_ITEMS)
        .collect()
}

fn boolean(value: &Variant<'_>) -> Option<bool> {
    match unwrapped(value) {
        Variant::Bool(value) => Some(*value),
        _ => None,
    }
}

fn double(value: &Variant<'_>) -> Option<f64> {
    match unwrapped(value) {
        Variant::F64(value) => Some(*value),
        _ => None,
    }
}

/// Microseconds as any integer type: `x` by the specification, `t` from Spotify.
fn micros(value: &Variant<'_>) -> Option<i64> {
    match unwrapped(value) {
        Variant::U8(value) => Some(i64::from(*value)),
        Variant::I16(value) => Some(i64::from(*value)),
        Variant::U16(value) => Some(i64::from(*value)),
        Variant::I32(value) => Some(i64::from(*value)),
        Variant::U32(value) => Some(i64::from(*value)),
        Variant::I64(value) => Some(*value),
        Variant::U64(value) => Some(i64::try_from(*value).unwrap_or(i64::MAX)),
        _ => None,
    }
}

/// Microseconds as a duration; a negative count is none.
pub(crate) fn duration(micros: i64) -> Duration {
    Duration::from_micros(u64::try_from(micros).unwrap_or(0))
}

fn text_of(props: &Props, key: &str) -> String {
    props
        .get::<OwnedVariant>(key)
        .as_deref()
        .map(line)
        .unwrap_or_default()
}

fn flag(props: &Props, key: &str) -> bool {
    props
        .get::<OwnedVariant>(key)
        .as_deref()
        .and_then(boolean)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zbus::ObjectPath;

    use super::*;
    use crate::state::Capabilities;

    const SECOND: Duration = Duration::from_secs(1);

    fn props(entries: Vec<(&'static str, Variant<'static>)>) -> Props {
        Props::from_entries(entries)
    }

    fn metadata(entries: Vec<(&'static str, Variant<'static>)>) -> Track {
        let props = props(vec![("Metadata", Variant::from(entries_of(entries)))]);
        track(&props.get::<OwnedVariant>("Metadata").unwrap())
    }

    fn entries_of(
        entries: Vec<(&'static str, Variant<'static>)>,
    ) -> HashMap<&'static str, Variant<'static>> {
        entries.into_iter().collect()
    }

    fn path(path: &'static str) -> Variant<'static> {
        Variant::from(ObjectPath::from_static_str(path).unwrap())
    }

    fn read(entries: Vec<(&'static str, Variant<'static>)>) -> Player {
        let mut player = unread(PlayerName("org.mpris.MediaPlayer2.test".into()), "test");
        apply_player(&props(entries), &mut player);
        player
    }

    #[test]
    fn metadata_reads_what_the_specification_says() {
        let track = metadata(vec![
            ("mpris:trackid", path("/org/mpd/Tracks/42")),
            ("mpris:length", Variant::from(215_000_000_i64)),
            ("mpris:artUrl", Variant::from("file:///tmp/cover.png")),
            ("xesam:title", Variant::from("Song")),
            ("xesam:artist", Variant::from(vec!["One", "Two"])),
            ("xesam:album", Variant::from("Album")),
            ("xesam:url", Variant::from("file:///music/song.flac")),
            ("xesam:trackNumber", Variant::from(3_i32)),
        ]);
        assert_eq!(
            track,
            Track {
                id: Some(TrackId("/org/mpd/Tracks/42".into())),
                title: "Song".into(),
                artists: vec!["One".into(), "Two".into()],
                album: "Album".into(),
                length: Some(215 * SECOND),
                art_url: "file:///tmp/cover.png".into(),
                art_file: String::new(),
                url: "file:///music/song.flac".into(),
            }
        );
    }

    #[test]
    fn a_sandboxed_player_gets_no_file_art() {
        let art = |url: &str, sandboxed| art_for(url.to_owned(), sandboxed);
        for file in [
            "file:///home/user/private.png",
            "FILE:/x.png",
            "/home/user/private.png",
        ] {
            assert_eq!(art(file, true), "", "{file}");
            assert_eq!(art(file, false), file, "{file}");
        }
        for other in ["https://example.org/cover.jpg", ""] {
            assert_eq!(art(other, true), other);
            assert_eq!(art(other, false), other);
        }
    }

    #[test]
    fn a_file_url_gives_a_path_and_nothing_else_does() {
        let file = |url: &str| art_file_of(url, false);
        assert_eq!(file("file:///tmp/cover.png"), "/tmp/cover.png");
        assert_eq!(file("FILE:///tmp/cover.png"), "/tmp/cover.png");
        assert_eq!(file("file://localhost/tmp/cover.png"), "/tmp/cover.png");
        assert_eq!(
            file("file:///tmp/my%20covers/a%23b.png"),
            "/tmp/my covers/a#b.png"
        );
        for none in [
            "",
            "https://example.org/cover.jpg",
            "http://example.org/cover.jpg",
            "/tmp/cover.png",
            "cover.png",
            "file:/tmp/cover.png",
            "file://remote.example/tmp/cover.png",
            "file://localhostile/tmp/cover.png",
            "file:///tmp/cover.png?size=big",
            "file:///tmp/cover.png#frag",
            "file://",
            "file:///tmp/a%00b.png",
            "file:///tmp/%ff.png",
            "file://tmp/cover.png",
        ] {
            assert_eq!(file(none), "", "{none:?}");
        }
    }

    #[test]
    fn a_sandboxed_player_gets_no_art_file() {
        assert_eq!(art_file_of("file:///tmp/cover.png", true), "");
        assert_eq!(
            art_file_of("file:///tmp/cover.png", false),
            "/tmp/cover.png"
        );
    }

    #[test]
    fn spotify_sends_a_string_track_id_an_unsigned_length_and_takes_any_artist_form() {
        let track = metadata(vec![
            (
                "mpris:trackid",
                Variant::from("spotify:track:4uLU6hMCjMI75M1A2tKUQC"),
            ),
            ("mpris:length", Variant::from(180_000_000_u64)),
            ("xesam:artist", Variant::from("Solo")),
            ("xesam:autoRating", Variant::from(0.5)),
        ]);
        assert_eq!(
            track.id,
            Some(TrackId("spotify:track:4uLU6hMCjMI75M1A2tKUQC".into()))
        );
        assert_eq!(track.length, Some(180 * SECOND));
        assert_eq!(track.artists, ["Solo"]);
    }

    #[test]
    fn mistyped_entries_are_empty_and_nested_ones_are_unwrapped() {
        let track = metadata(vec![
            ("mpris:trackid", Variant::from(7_u32)),
            ("mpris:length", Variant::from("long")),
            (
                "xesam:title",
                Variant::Variant(Box::new(Variant::from("Nested"))),
            ),
            ("xesam:album", Variant::from(true)),
            ("xesam:artist", Variant::from(vec!["", "Someone", ""])),
        ]);
        assert_eq!(track.id, None);
        assert_eq!(track.length, None);
        assert_eq!(track.title, "Nested");
        assert_eq!(track.album, "");
        assert_eq!(track.artists, ["Someone"]);
    }

    #[test]
    fn no_track_and_a_length_that_isnt_one_are_none() {
        let track = metadata(vec![
            ("mpris:trackid", path(NO_TRACK)),
            ("mpris:length", Variant::from(-1_i64)),
        ]);
        assert_eq!(track.id, None);
        assert_eq!(track.length, None);
        let stream = metadata(vec![("mpris:length", Variant::from(0_i32))]);
        assert_eq!(stream.length, None);
    }

    #[test]
    fn metadata_of_strings_is_read_and_one_that_isnt_a_dictionary_is_no_track() {
        let strings: HashMap<&str, &str> = HashMap::from([("xesam:title", "Plain")]);
        let of_strings = props(vec![("Metadata", Variant::from(strings))]);
        let metadata = |props: &Props| props.get::<OwnedVariant>("Metadata").unwrap();
        assert_eq!(track(&metadata(&of_strings)).title, "Plain");
        let not_a_dictionary = props(vec![("Metadata", Variant::from("nothing"))]);
        assert_eq!(track(&metadata(&not_a_dictionary)), Track::default());
    }

    #[test]
    fn the_player_interface_reads_into_plain_data() {
        let player = read(vec![
            ("PlaybackStatus", Variant::from("Playing")),
            ("LoopStatus", Variant::from("Playlist")),
            ("Shuffle", Variant::from(true)),
            ("Volume", Variant::from(0.25)),
            ("Rate", Variant::from(1.5)),
            ("CanControl", Variant::from(true)),
            ("CanPlay", Variant::from(true)),
            ("CanPause", Variant::from(true)),
            ("CanGoNext", Variant::from(true)),
            ("CanGoPrevious", Variant::from(false)),
            ("CanSeek", Variant::from(true)),
            ("Position", Variant::from(12_500_000_i64)),
            (
                "Metadata",
                Variant::from(entries_of(vec![("xesam:title", Variant::from("Song"))])),
            ),
        ]);
        assert_eq!(player.status, PlaybackStatus::Playing);
        assert_eq!(player.loop_status, Some(LoopStatus::Playlist));
        assert_eq!(player.shuffle, Some(true));
        assert_eq!(player.volume, Some(0.25));
        assert!((player.rate - 1.5).abs() < f64::EPSILON);
        assert_eq!(
            player.can,
            Capabilities {
                control: true,
                play: true,
                pause: true,
                next: true,
                previous: false,
                seek: true,
                raise: false,
            }
        );
        assert_eq!(player.track.title, "Song");
    }

    #[test]
    fn the_position_is_read_apart_from_the_properties() {
        let with = props(vec![("Position", Variant::from(12_500_000_i64))]);
        assert_eq!(position(&with), Some(Duration::from_millis(12_500)));
        // Spotify sends it unsigned, and a player may send it negative
        let unsigned = props(vec![("Position", Variant::from(3_000_000_u64))]);
        assert_eq!(position(&unsigned), Some(3 * SECOND));
        let negative = props(vec![("Position", Variant::from(-3_i64))]);
        assert_eq!(position(&negative), Some(Duration::ZERO));
        let without = props(Vec::new());
        assert_eq!(position(&without), None);
        assert_eq!(position_of(&Variant::from(2_000_000_i64)), Some(2 * SECOND));
        assert_eq!(position_of(&Variant::from("soon")), None);
    }

    #[test]
    fn missing_and_mistyped_player_properties_take_their_defaults() {
        let player = read(vec![
            ("PlaybackStatus", Variant::from("buffering")),
            ("LoopStatus", Variant::from("sometimes")),
            ("Shuffle", Variant::from("yes")),
            ("Volume", Variant::from(f64::NAN)),
            ("Rate", Variant::from(0.0)),
            ("CanPlay", Variant::from(1_u32)),
        ]);
        assert_eq!(player.status, PlaybackStatus::Stopped);
        assert_eq!(player.loop_status, None);
        assert_eq!(player.shuffle, None);
        assert_eq!(player.volume, None);
        assert!((player.rate - 1.0).abs() < f64::EPSILON);
        assert_eq!(player.can, Capabilities::default());
        assert_eq!(player.track, Track::default());
    }

    #[test]
    fn statuses_are_read_in_any_case_and_odd_numbers_are_kept_in_range() {
        let player = read(vec![
            ("PlaybackStatus", Variant::from("paused")),
            ("LoopStatus", Variant::from("none")),
            ("Volume", Variant::from(-0.5)),
            ("Rate", Variant::from(-1.0)),
        ]);
        assert_eq!(player.status, PlaybackStatus::Paused);
        assert_eq!(player.loop_status, Some(LoopStatus::Off));
        assert_eq!(player.volume, Some(0.0));
        assert!((player.rate - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_read_replaces_what_was_read_before() {
        let mut player = read(vec![("Shuffle", Variant::from(true))]);
        apply_player(&props(Vec::new()), &mut player);
        assert_eq!(player.shuffle, None);
    }

    #[test]
    fn the_root_interface_names_the_player() {
        let mut player = read(Vec::new());
        apply_root(
            &props(vec![
                ("Identity", Variant::from("Mozilla Firefox")),
                ("DesktopEntry", Variant::from("firefox")),
                ("CanRaise", Variant::from(true)),
                ("CanQuit", Variant::from(false)),
            ]),
            &mut player,
        );
        assert_eq!(player.identity, "Mozilla Firefox");
        assert_eq!(player.desktop_entry, "firefox");
        assert!(player.can.raise);
    }

    #[test]
    fn the_app_is_the_bus_name_without_prefix_and_instance() {
        assert_eq!(app_of("org.mpris.MediaPlayer2.spotify"), Some("spotify"));
        assert_eq!(
            app_of("org.mpris.MediaPlayer2.firefox.instance_1_23"),
            Some("firefox")
        );
        assert_eq!(
            app_of("org.mpris.MediaPlayer2.chromium.instance10293"),
            Some("chromium")
        );
        assert_eq!(
            app_of("org.mpris.MediaPlayer2.kdeconnect.mpris_000001"),
            Some("kdeconnect.mpris_000001")
        );
        assert_eq!(app_of("org.mpris.MediaPlayer2"), None);
        assert_eq!(app_of("org.mpris.MediaPlayer2."), None);
        assert_eq!(app_of("org.mpris.MediaPlayer2..instance1"), None);
        assert_eq!(app_of("org.freedesktop.Notifications"), None);
        assert_eq!(app_of("org.mpris.MediaPlayer2.playerctld"), None);
        assert_eq!(
            app_of("org.mpris.MediaPlayer2.playerctld.instance1"),
            None,
            "an instance of the mirror too"
        );
        assert_eq!(
            app_of("org.mpris.MediaPlayer2.playerctld2"),
            Some("playerctld2")
        );
    }

    #[test]
    fn a_track_id_and_the_urls_are_bounded() {
        let huge = "u".repeat(1 << 20);
        let track = metadata(vec![
            ("mpris:trackid", Variant::from(huge.clone())),
            ("mpris:artUrl", Variant::from(huge.clone())),
            ("xesam:url", Variant::from(huge)),
        ]);
        assert_eq!(track.id.unwrap().0.chars().count(), MAX_TEXT_CHARS);
        assert_eq!(track.art_url.chars().count(), MAX_TEXT_CHARS);
        assert_eq!(track.url.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn text_from_a_player_is_bounded_and_cleaned() {
        let huge = "t".repeat(1 << 20);
        let artists: Vec<String> = (0..1000)
            .map(|index| format!("a{index}\u{202e}\n"))
            .collect();
        let track = metadata(vec![
            ("xesam:title", Variant::from(format!("{huge}\u{202e}"))),
            ("xesam:album", Variant::from("Al\nbum\u{7}")),
            ("xesam:artist", Variant::from(artists)),
        ]);
        assert_eq!(track.title.chars().count(), MAX_NAME_CHARS);
        assert_eq!(track.album, "Al bum");
        assert_eq!(track.artists.len(), MAX_LIST_ITEMS);
        assert_eq!(track.artists[0], "a0 ");
    }
}
