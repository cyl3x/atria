//! Fake MPRIS players on the session bus, each on a connection of its own as
//! `org.mpris.MediaPlayer2.<name>`: a playlist whose covers are PNG files made up at the start, a
//! position that moves while playing, the next track when one ends, and the player's commands
//! (play, pause, stop, next, previous, seek, set position, volume, loop, shuffle, rate) acting as
//! a player's do, with `Seeked` after every jump.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep};
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

use crate::Error;
use crate::bus::{
    self, Call, INVALID_ARGS, Method, PROPERTIES, Reply, Served, Spec, Tree, path_value, props,
};
use crate::control::{Fake, Part, Registry};
use crate::image::{self, Colour};
use crate::power;

const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const NOT_SUPPORTED: &str = "org.freedesktop.DBus.Error.NotSupported";
/// Previous within this far into a track goes to the previous one; later, to the track's start.
const RESTART: Duration = Duration::from_secs(3);
const MINIMUM_RATE: f64 = 0.5;
const MAXIMUM_RATE: f64 = 2.0;
/// Covers' size in pixels.
const COVER: u32 = 256;

/// One `[[media]]` player.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) struct Scenario {
    /// The end of its bus name, `org.mpris.MediaPlayer2.<name>`.
    name: String,
    identity: String,
    desktop_entry: Option<String>,
    #[serde(default)]
    status: Status,
    /// The track it's at, from 1.
    #[serde(default = "first")]
    current: usize,
    /// Seconds into that track.
    #[serde(default)]
    position: f64,
    #[serde(default = "full")]
    volume: f64,
    #[serde(default, rename = "loop")]
    loop_status: Loop,
    #[serde(default)]
    shuffle: bool,
    #[serde(rename = "track")]
    tracks: Vec<TrackScenario>,
}

fn first() -> usize {
    1
}

fn full() -> f64 {
    1.0
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct TrackScenario {
    title: String,
    #[serde(default)]
    artist: Vec<String>,
    #[serde(default)]
    album: String,
    /// Seconds.
    length: f64,
    /// A cover made up of these colours, one or two; none without.
    #[serde(default)]
    art: Vec<Colour>,
    /// A PNG file used as the cover as it is, instead of colours made up into one.
    art_file: Option<PathBuf>,
    url: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Status {
    Playing,
    #[default]
    Paused,
    Stopped,
}

impl Status {
    fn mpris(self) -> &'static str {
        match self {
            Self::Playing => "Playing",
            Self::Paused => "Paused",
            Self::Stopped => "Stopped",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Loop {
    #[default]
    None,
    Track,
    Playlist,
}

impl Loop {
    fn mpris(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Track => "Track",
            Self::Playlist => "Playlist",
        }
    }

    fn from_mpris(text: &str) -> Option<Self> {
        match text {
            "None" => Some(Self::None),
            "Track" => Some(Self::Track),
            "Playlist" => Some(Self::Playlist),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct Track {
    id: String,
    title: String,
    artists: Vec<String>,
    album: String,
    length: Duration,
    art_url: Option<String>,
    url: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Model {
    identity: String,
    desktop_entry: Option<String>,
    tracks: Vec<Track>,
    current: usize,
    status: Status,
    /// Where the track was at `since`; it moves on from there at `rate` while playing.
    position: Duration,
    since: Instant,
    rate: f64,
    volume: f64,
    loop_status: Loop,
    shuffle: bool,
    /// Wakes the task that ends tracks, to look at the playlist again.
    wake: Arc<Notify>,
}

impl Model {
    fn track(&self) -> Option<&Track> {
        self.tracks.get(self.current)
    }

    fn length(&self) -> Duration {
        self.track().map_or(Duration::ZERO, |track| track.length)
    }

    fn position(&self) -> Duration {
        let moved = if self.status == Status::Playing {
            self.since.elapsed().mul_f64(self.rate)
        } else {
            Duration::ZERO
        };
        (self.position + moved).min(self.length())
    }

    /// Takes the position as it is now, for a change of status, rate, or track.
    fn settle(&mut self, position: Duration) {
        self.position = position.min(self.length());
        self.since = Instant::now();
    }

    /// How long until the track ends, while playing.
    fn remaining(&self) -> Option<Duration> {
        (self.status == Status::Playing).then(|| {
            self.length()
                .saturating_sub(self.position())
                .div_f64(self.rate)
        })
    }

    fn can_go_next(&self) -> bool {
        self.current + 1 < self.tracks.len() || self.loop_status == Loop::Playlist
    }

    fn can_go_previous(&self) -> bool {
        self.current > 0 || self.loop_status == Loop::Playlist
    }

    fn play(&mut self) {
        let position = if self.status == Status::Stopped {
            Duration::ZERO
        } else {
            self.position()
        };
        self.status = Status::Playing;
        self.settle(position);
    }

    fn pause(&mut self) {
        if self.status == Status::Playing {
            let position = self.position();
            self.status = Status::Paused;
            self.settle(position);
        }
    }

    fn stop(&mut self) {
        self.status = Status::Stopped;
        self.settle(Duration::ZERO);
    }

    fn next(&mut self) {
        if self.current + 1 < self.tracks.len() {
            self.current += 1;
        } else if self.loop_status == Loop::Playlist {
            self.current = 0;
        } else {
            return;
        }
        self.settle(Duration::ZERO);
    }

    fn previous(&mut self) {
        if self.position() <= RESTART {
            if self.current > 0 {
                self.current -= 1;
            } else if self.loop_status == Loop::Playlist {
                self.current = self.tracks.len().saturating_sub(1);
            }
        }
        self.settle(Duration::ZERO);
    }

    /// The track came to its end: again, the next one, or the end of the playlist.
    fn ended(&mut self) {
        if self.remaining().is_none_or(|left| !left.is_zero()) {
            return;
        }
        if self.loop_status == Loop::Track {
            self.settle(Duration::ZERO);
        } else if self.can_go_next() {
            self.next();
        } else {
            self.current = 0;
            self.stop();
        }
    }

    /// Moves by `offset` microseconds; past the end, to the next track. Returns where it is.
    fn seek(&mut self, offset: i64) -> Duration {
        let now = micros(self.position());
        let target = now.saturating_add(offset).max(0);
        if target > micros(self.length()) {
            self.next();
        } else {
            self.settle(duration(target));
        }
        self.position()
    }
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

fn duration(micros: i64) -> Duration {
    Duration::from_micros(u64::try_from(micros).unwrap_or_default())
}

fn render(model: &Model) -> Tree {
    let mut tree = Tree::default();
    let mut root = props([
        ("Identity", Variant::from(model.identity.clone())),
        ("CanQuit", Variant::from(false)),
        ("CanRaise", Variant::from(false)),
        ("HasTrackList", Variant::from(false)),
        ("SupportedUriSchemes", Variant::from(vec!["file"])),
        (
            "SupportedMimeTypes",
            Variant::from(vec!["audio/flac", "audio/mpeg"]),
        ),
    ]);
    if let Some(entry) = &model.desktop_entry {
        root.insert("DesktopEntry".to_owned(), Variant::from(entry.clone()));
    }
    tree.add(PATH, ROOT, root);
    let mut metadata: HashMap<&str, Variant<'static>> = HashMap::new();
    if let Some(track) = model.track() {
        metadata.insert("mpris:trackid", path_value(&track.id));
        metadata.insert("mpris:length", Variant::from(micros(track.length)));
        metadata.insert("xesam:title", Variant::from(track.title.clone()));
        metadata.insert("xesam:artist", Variant::from(track.artists.clone()));
        metadata.insert("xesam:album", Variant::from(track.album.clone()));
        let number = i32::try_from(model.current + 1).unwrap_or(i32::MAX);
        metadata.insert("xesam:trackNumber", Variant::from(number));
        if let Some(art) = &track.art_url {
            metadata.insert("mpris:artUrl", Variant::from(art.clone()));
        }
        if let Some(url) = &track.url {
            metadata.insert("xesam:url", Variant::from(url.clone()));
        }
    }
    tree.add(
        PATH,
        PLAYER,
        props([
            ("PlaybackStatus", Variant::from(model.status.mpris())),
            ("LoopStatus", Variant::from(model.loop_status.mpris())),
            ("Shuffle", Variant::from(model.shuffle)),
            ("Rate", Variant::from(model.rate)),
            ("MinimumRate", Variant::from(MINIMUM_RATE)),
            ("MaximumRate", Variant::from(MAXIMUM_RATE)),
            ("Volume", Variant::from(model.volume)),
            ("Metadata", Variant::from(metadata)),
            ("Position", Variant::from(micros(model.position()))),
            ("CanGoNext", Variant::from(model.can_go_next())),
            ("CanGoPrevious", Variant::from(model.can_go_previous())),
            ("CanPlay", Variant::from(model.track().is_some())),
            ("CanPause", Variant::from(model.track().is_some())),
            ("CanSeek", Variant::from(model.track().is_some())),
            ("CanControl", Variant::from(true)),
        ]),
    );
    tree
}

const METHODS: &[Method] = &[
    Method::new(ROOT, "Raise", &[], &[]),
    Method::new(ROOT, "Quit", &[], &[]),
    Method::new(PLAYER, "Next", &[], &[]),
    Method::new(PLAYER, "Previous", &[], &[]),
    Method::new(PLAYER, "Pause", &[], &[]),
    Method::new(PLAYER, "PlayPause", &[], &[]),
    Method::new(PLAYER, "Stop", &[], &[]),
    Method::new(PLAYER, "Play", &[], &[]),
    Method::new(PLAYER, "Seek", &["x"], &[]),
    Method::new(PLAYER, "SetPosition", &["o", "x"], &[]),
    Method::new(PLAYER, "OpenUri", &["s"], &[]),
];

/// A `file://` URI for `path`.
fn file_uri(path: &Path) -> String {
    let encoded: String = path
        .to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    format!("file://{encoded}")
}

/// Starts each player on the bus at `address`, its covers written to `art`.
pub(crate) async fn start(
    address: &str,
    players: Vec<Scenario>,
    art: &Path,
    registry: &Registry,
) -> Result<(), Error> {
    fs::create_dir_all(art).map_err(|source| Error::Write {
        path: art.to_owned(),
        source,
    })?;
    let mut parts: Vec<Arc<dyn Part>> = Vec::new();
    for (index, mut player) in players.into_iter().enumerate() {
        let tracks = tracks(std::mem::take(&mut player.tracks), &player.name, art, index)?;
        let model = new_model(&player, tracks.clone())?;
        let (connection, calls) = bus::connect(address).await?;
        let wake = Arc::clone(&model.wake);
        let served = Served::new(
            connection,
            model,
            Spec {
                name: "MPRIS",
                render,
                methods: METHODS,
                object_manager: None,
                quiet: &[],
                unannounced: &["Position"],
            },
        );
        bus::serve(Arc::clone(&served), calls, handle);
        served
            .own(&format!("org.mpris.MediaPlayer2.{}", player.name))
            .await?;
        served.restore_with(move |model| {
            if let Ok(mut fresh) = new_model(&player, tracks.clone()) {
                fresh.wake = Arc::clone(&model.wake);
                *model = fresh;
                model.wake.notify_one();
            }
        });
        parts.push(Arc::clone(&served) as Arc<dyn Part>);
        if std::env::var_os(power::STILL).is_none() {
            tokio::spawn(end_tracks(served, wake));
        }
    }
    registry.register(Fake::new("media", parts));
    Ok(())
}

/// The tracks of a player, with their covers written.
fn tracks(
    tracks: Vec<TrackScenario>,
    player: &str,
    art: &Path,
    index: usize,
) -> Result<Vec<Track>, Error> {
    let file_name: String = player
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    tracks
        .into_iter()
        .enumerate()
        .map(|(number, track)| {
            let art_url = match track.art.as_slice() {
                _ if track.art_file.is_some() => track.art_file.as_deref().map(file_uri),
                [] => None,
                [from, to @ ..] if to.len() <= 1 => {
                    let path = art.join(format!("{file_name}-{number}.png"));
                    image::write_cover(&path, COVER, *from, to.first().copied().unwrap_or(*from))?;
                    Some(file_uri(&path))
                }
                _ => {
                    return Err(Error::Scenario {
                        problem: format!("gives {:?} more than two colours of art", track.title),
                    });
                }
            };
            let length = Duration::try_from_secs_f64(track.length)
                .ok()
                .filter(|length| *length >= Duration::from_secs(1))
                .ok_or_else(|| Error::Scenario {
                    problem: format!("gives {:?} a length under a second", track.title),
                })?;
            Ok(Track {
                id: format!("/org/atria/fakes/player{index}/track{number}"),
                title: track.title,
                artists: track.artist,
                album: track.album,
                length,
                art_url,
                url: track.url,
            })
        })
        .collect()
}

fn new_model(player: &Scenario, tracks: Vec<Track>) -> Result<Model, Error> {
    let current = player.current.saturating_sub(1);
    if current >= tracks.len() {
        return Err(Error::Scenario {
            problem: format!(
                "has player {} at track {}, which it lacks",
                player.name, player.current
            ),
        });
    }
    let mut model = Model {
        identity: player.identity.clone(),
        desktop_entry: player.desktop_entry.clone(),
        tracks,
        current,
        status: player.status,
        position: Duration::ZERO,
        since: Instant::now(),
        rate: 1.0,
        volume: player.volume.clamp(0.0, 1.0),
        loop_status: player.loop_status,
        shuffle: player.shuffle,
        wake: Arc::new(Notify::new()),
    };
    model.settle(Duration::try_from_secs_f64(player.position).unwrap_or_default());
    Ok(model)
}

/// Moves on when a track ends; woken by every command, which may change when that is.
async fn end_tracks(served: Arc<Served<Model>>, wake: Arc<Notify>) {
    loop {
        match served.read(Model::remaining) {
            Some(left) => {
                tokio::select! {
                    () = sleep(left) => served.change(Model::ended).await,
                    () = wake.notified() => {}
                }
            }
            None => wake.notified().await,
        }
    }
}

async fn handle(served: Arc<Served<Model>>, call: Call) -> Reply {
    let reply = match (call.interface.as_str(), call.member.as_str()) {
        (ROOT, "Raise" | "Quit") => call.done(),
        (PLAYER, "Play") => command(&served, &call, Model::play).await,
        (PLAYER, "Pause") => command(&served, &call, Model::pause).await,
        (PLAYER, "PlayPause") => {
            command(&served, &call, |model| {
                if model.status == Status::Playing {
                    model.pause();
                } else {
                    model.play();
                }
            })
            .await
        }
        (PLAYER, "Stop") => command(&served, &call, Model::stop).await,
        (PLAYER, "Next") => command(&served, &call, Model::next).await,
        (PLAYER, "Previous") => command(&served, &call, Model::previous).await,
        (PLAYER, "Seek") => match call.args::<(i64,)>() {
            Ok((offset,)) => {
                let at = served.change(|model| model.seek(offset)).await;
                served.emit(PATH, PLAYER, "Seeked", &(micros(at),)).await;
                call.done()
            }
            Err(reply) => reply,
        },
        (PLAYER, "SetPosition") => match call.args::<(OwnedObjectPath, i64)>() {
            Ok((track, position)) => {
                let moved = served
                    .change(|model| {
                        let current = model.track().is_some_and(|now| now.id == track.as_str());
                        let fits = (0..=micros(model.length())).contains(&position);
                        (current && fits).then(|| model.settle(duration(position)))
                    })
                    .await;
                if moved.is_some() {
                    served.emit(PATH, PLAYER, "Seeked", &(position,)).await;
                }
                call.done()
            }
            Err(reply) => reply,
        },
        (PLAYER, "OpenUri") => call.fail(NOT_SUPPORTED, "this player opens nothing"),
        (PROPERTIES, "Set") => set(&served, &call).await,
        _ => call.unknown(),
    };
    served.read(|model| model.wake.notify_one());
    reply
}

async fn command(served: &Served<Model>, call: &Call, change: fn(&mut Model)) -> Reply {
    served.change(change).await;
    call.done()
}

async fn set(served: &Served<Model>, call: &Call) -> Reply {
    let (_interface, name, value) = match call.args::<(String, String, OwnedVariant)>() {
        Ok(args) => args,
        Err(reply) => return reply,
    };
    let number = f64::try_from(&value).ok();
    let flag = bool::try_from(&value).ok();
    let text = String::try_from(value).ok();
    let set = served
        .change(|model| match (name.as_str(), number, flag, text) {
            ("Volume", Some(volume), _, _) => {
                model.volume = volume.clamp(0.0, 1.0);
                true
            }
            ("Rate", Some(rate), _, _) if rate > 0.0 => {
                let position = model.position();
                model.rate = rate.clamp(MINIMUM_RATE, MAXIMUM_RATE);
                model.settle(position);
                true
            }
            ("Shuffle", _, Some(shuffle), _) => {
                model.shuffle = shuffle;
                true
            }
            ("LoopStatus", _, _, Some(text)) => Loop::from_mpris(&text)
                .map(|loop_status| model.loop_status = loop_status)
                .is_some(),
            _ => false,
        })
        .await;
    if set {
        call.done()
    } else {
        call.fail(INVALID_ARGS, format!("{name} can't be set to that"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(status: &str, loop_status: &str) -> Model {
        let mut scenario: Scenario = toml::from_str(&format!(
            r#"
            name = "test"
            identity = "Test"
            status = "{status}"
            current = 2
            position = 10.0
            loop = "{loop_status}"
            [[track]]
            title = "One"
            length = 100.0
            [[track]]
            title = "Two"
            length = 200.0
            "#
        ))
        .unwrap();
        let dir = std::env::temp_dir();
        let tracks = tracks(std::mem::take(&mut scenario.tracks), "test", &dir, 0);
        new_model(&scenario, tracks.unwrap()).unwrap()
    }

    #[test]
    fn previous_restarts_a_track_once_into_it() {
        let mut model = player("paused", "none");
        assert_eq!(model.current, 1);
        model.previous();
        assert_eq!(model.current, 1);
        assert_eq!(model.position(), Duration::ZERO);
        model.previous();
        assert_eq!(model.current, 0);
    }

    #[test]
    fn the_last_track_ends_the_playlist_unless_it_loops() {
        let mut model = player("playing", "none");
        assert!(!model.can_go_next());
        model.settle(model.length());
        model.ended();
        assert_eq!(model.status, Status::Stopped);
        assert_eq!(model.current, 0);

        let mut model = player("playing", "playlist");
        model.settle(model.length());
        model.ended();
        assert_eq!(model.status, Status::Playing);
        assert_eq!(model.current, 0);
    }

    #[test]
    fn seeking_past_the_end_goes_to_the_next_track() {
        let mut model = player("paused", "playlist");
        let at = model.seek(micros(Duration::from_secs(5)));
        assert_eq!(at, Duration::from_secs(15));
        model.seek(micros(Duration::from_secs(500)));
        assert_eq!(model.current, 0);
        assert_eq!(model.seek(-micros(Duration::from_secs(5))), Duration::ZERO);
    }

    #[test]
    fn a_paused_player_keeps_its_position() {
        let model = player("paused", "none");
        assert_eq!(model.position(), Duration::from_secs(10));
        assert_eq!(model.remaining(), None);
    }

    #[test]
    fn file_uris_escape_what_a_path_may_hold() {
        assert_eq!(
            file_uri(Path::new("/run/a b/ä.png")),
            "file:///run/a%20b/%C3%A4.png"
        );
    }
}
